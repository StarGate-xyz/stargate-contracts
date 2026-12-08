//! Stargate compliance oracle.
//!
//! An admin-managed allow/block list. The backend calls [`ComplianceContract::is_allowed`]
//! before it builds any payment XDR, and the reconciler calls it again when it screens
//! the sender of an inbound payment.
//!
//! Rules:
//! - A block always wins over an allow, including a time-bounded allow.
//! - An address is only allowed if it was allowed explicitly, either permanently or
//!   until a ledger timestamp that is still in the future.
//! - Every mutating entry point needs admin auth and is rejected while the contract is paused.
//!   Reads keep working while paused.
//! - Admin transfer takes two steps: the current admin proposes, the new admin accepts.
#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, Address, Env,
};

/// Persistent entries live for about 30 days between touches (5s ledgers).
const ENTRY_TTL_LEDGERS: u32 = 518_400;
/// Extend an entry when it has less than about 15 days left.
const ENTRY_TTL_THRESHOLD: u32 = ENTRY_TTL_LEDGERS / 2;

#[contracttype]
#[derive(Clone)]
enum DataKey {
    Admin,
    PendingAdmin,
    Paused,
    Allowed(Address),
    Blocked(Address),
    AllowedUntil(Address),
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum ComplianceError {
    Paused = 1,
    NoPendingAdmin = 2,
    ExpiryNotInFuture = 3,
    AlreadyPaused = 4,
    NotPaused = 5,
}

/// The screening status of an address, as stored. `is_allowed` is the only call that
/// applies the precedence rules; `status` is for dashboards and audits.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AddressStatus {
    Unknown,
    Allowed,
    AllowedUntil(u64),
    Blocked,
}

#[contractevent(topics = ["compliance", "allowed"])]
pub struct AddressAllowed {
    #[topic]
    pub address: Address,
}

#[contractevent(topics = ["compliance", "allowed_until"])]
pub struct AddressAllowedUntil {
    #[topic]
    pub address: Address,
    pub expires_at: u64,
}

#[contractevent(topics = ["compliance", "blocked"])]
pub struct AddressBlocked {
    #[topic]
    pub address: Address,
}

#[contractevent(topics = ["compliance", "cleared"])]
pub struct AddressCleared {
    #[topic]
    pub address: Address,
}

#[contractevent(topics = ["compliance", "admin_proposed"])]
pub struct AdminProposed {
    pub current: Address,
    pub proposed: Address,
}

#[contractevent(topics = ["compliance", "admin_accepted"])]
pub struct AdminAccepted {
    pub previous: Address,
    pub admin: Address,
}

#[contractevent(topics = ["compliance", "paused"])]
pub struct Paused {
    pub admin: Address,
}

#[contractevent(topics = ["compliance", "unpaused"])]
pub struct Unpaused {
    pub admin: Address,
}

#[contract]
pub struct ComplianceContract;

#[contractimpl]
impl ComplianceContract {
    /// Runs once, atomically with deployment, so there is no window in which someone
    /// else can initialise the contract first.
    pub fn __constructor(env: Env, admin: Address) {
        env.storage().instance().set(&DataKey::Admin, &admin);
        env.storage().instance().set(&DataKey::Paused, &false);
    }

    // ---------------------------------------------------------------- reads

    /// True only if the address is explicitly allowed (permanently, or until a future
    /// timestamp) and is not blocked.
    pub fn is_allowed(env: Env, address: Address) -> bool {
        let store = env.storage().persistent();
        if store.has(&DataKey::Blocked(address.clone())) {
            return false;
        }
        if store.has(&DataKey::Allowed(address.clone())) {
            return true;
        }
        match store.get::<_, u64>(&DataKey::AllowedUntil(address)) {
            Some(expires_at) => env.ledger().timestamp() < expires_at,
            None => false,
        }
    }

    /// The stored status of an address. Block wins over any allow.
    pub fn status(env: Env, address: Address) -> AddressStatus {
        let store = env.storage().persistent();
        if store.has(&DataKey::Blocked(address.clone())) {
            AddressStatus::Blocked
        } else if store.has(&DataKey::Allowed(address.clone())) {
            AddressStatus::Allowed
        } else if let Some(t) = store.get::<_, u64>(&DataKey::AllowedUntil(address)) {
            AddressStatus::AllowedUntil(t)
        } else {
            AddressStatus::Unknown
        }
    }

    pub fn admin(env: Env) -> Address {
        Self::read_admin(&env)
    }

    pub fn pending_admin(env: Env) -> Option<Address> {
        env.storage().instance().get(&DataKey::PendingAdmin)
    }

    pub fn is_paused(env: Env) -> bool {
        env.storage()
            .instance()
            .get(&DataKey::Paused)
            .unwrap_or(false)
    }

    // ------------------------------------------------------------- mutations

    /// Allow an address permanently. Replaces any time-bounded allow. Does not lift a block:
    /// call `clear_address` first.
    pub fn allow_address(env: Env, address: Address) -> Result<(), ComplianceError> {
        Self::require_admin_unpaused(&env)?;
        let store = env.storage().persistent();
        store.remove(&DataKey::AllowedUntil(address.clone()));
        let key = DataKey::Allowed(address.clone());
        store.set(&key, &true);
        store.extend_ttl(&key, ENTRY_TTL_THRESHOLD, ENTRY_TTL_LEDGERS);
        AddressAllowed { address }.publish(&env);
        Ok(())
    }

    /// Allow an address until `expires_at` (ledger timestamp, seconds). Replaces any
    /// permanent allow.
    pub fn allow_address_until(
        env: Env,
        address: Address,
        expires_at: u64,
    ) -> Result<(), ComplianceError> {
        Self::require_admin_unpaused(&env)?;
        if expires_at <= env.ledger().timestamp() {
            return Err(ComplianceError::ExpiryNotInFuture);
        }
        let store = env.storage().persistent();
        store.remove(&DataKey::Allowed(address.clone()));
        let key = DataKey::AllowedUntil(address.clone());
        store.set(&key, &expires_at);
        store.extend_ttl(&key, ENTRY_TTL_THRESHOLD, ENTRY_TTL_LEDGERS);
        AddressAllowedUntil {
            address,
            expires_at,
        }
        .publish(&env);
        Ok(())
    }

    /// Block an address. Takes precedence over any allow until cleared.
    pub fn block_address(env: Env, address: Address) -> Result<(), ComplianceError> {
        Self::require_admin_unpaused(&env)?;
        let store = env.storage().persistent();
        let key = DataKey::Blocked(address.clone());
        store.set(&key, &true);
        store.extend_ttl(&key, ENTRY_TTL_THRESHOLD, ENTRY_TTL_LEDGERS);
        AddressBlocked { address }.publish(&env);
        Ok(())
    }

    /// Remove every allow and block entry for an address. It returns to `Unknown`,
    /// which `is_allowed` treats as not allowed.
    pub fn clear_address(env: Env, address: Address) -> Result<(), ComplianceError> {
        Self::require_admin_unpaused(&env)?;
        let store = env.storage().persistent();
        store.remove(&DataKey::Allowed(address.clone()));
        store.remove(&DataKey::AllowedUntil(address.clone()));
        store.remove(&DataKey::Blocked(address.clone()));
        AddressCleared { address }.publish(&env);
        Ok(())
    }

    /// Step one of an admin handover. Overwrites any earlier proposal.
    pub fn transfer_admin(env: Env, new_admin: Address) -> Result<(), ComplianceError> {
        let current = Self::require_admin_unpaused(&env)?;
        env.storage()
            .instance()
            .set(&DataKey::PendingAdmin, &new_admin);
        AdminProposed {
            current,
            proposed: new_admin,
        }
        .publish(&env);
        Ok(())
    }

    /// Step two: the proposed admin accepts. Allowed while paused, so a lost or
    /// compromised admin key can be rotated out during an incident.
    pub fn accept_admin(env: Env) -> Result<(), ComplianceError> {
        let pending: Address = env
            .storage()
            .instance()
            .get(&DataKey::PendingAdmin)
            .ok_or(ComplianceError::NoPendingAdmin)?;
        pending.require_auth();
        let previous = Self::read_admin(&env);
        env.storage().instance().set(&DataKey::Admin, &pending);
        env.storage().instance().remove(&DataKey::PendingAdmin);
        Self::bump_instance(&env);
        AdminAccepted {
            previous,
            admin: pending,
        }
        .publish(&env);
        Ok(())
    }

    pub fn pause(env: Env) -> Result<(), ComplianceError> {
        let admin = Self::require_admin(&env);
        if Self::is_paused(env.clone()) {
            return Err(ComplianceError::AlreadyPaused);
        }
        env.storage().instance().set(&DataKey::Paused, &true);
        Paused { admin }.publish(&env);
        Ok(())
    }

    pub fn unpause(env: Env) -> Result<(), ComplianceError> {
        let admin = Self::require_admin(&env);
        if !Self::is_paused(env.clone()) {
            return Err(ComplianceError::NotPaused);
        }
        env.storage().instance().set(&DataKey::Paused, &false);
        Unpaused { admin }.publish(&env);
        Ok(())
    }

    // -------------------------------------------------------------- helpers

    fn read_admin(env: &Env) -> Address {
        // Set by the constructor, so it always exists in a deployed contract.
        env.storage()
            .instance()
            .get(&DataKey::Admin)
            .expect("admin is set at construction")
    }

    fn require_admin(env: &Env) -> Address {
        let admin = Self::read_admin(env);
        admin.require_auth();
        Self::bump_instance(env);
        admin
    }

    fn require_admin_unpaused(env: &Env) -> Result<Address, ComplianceError> {
        if Self::is_paused(env.clone()) {
            return Err(ComplianceError::Paused);
        }
        Ok(Self::require_admin(env))
    }

    fn bump_instance(env: &Env) {
        env.storage()
            .instance()
            .extend_ttl(ENTRY_TTL_THRESHOLD, ENTRY_TTL_LEDGERS);
    }
}

#[cfg(test)]
mod test;

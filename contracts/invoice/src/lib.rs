//! Stargate invoice registry.
//!
//! The on-chain record of each invoice's lifecycle. Payments never pass through this
//! contract: the payer pays the merchant's muxed address directly, and this contract
//! holds no funds. The admin is the reconciler's signing key. It records invoices when
//! the API creates them and attests payment once it has matched a ledger payment, so
//! "was invoice X paid, by which transaction, and when" doesn't depend on trusting
//! Stargate's database.
//!
//! Lifecycle: `Pending` → `Paid` | `Cancelled` | `Expired`. All three are terminal.
//!
//! Rules:
//! - Amounts are `i128` stroops (1 USDC = 10_000_000) and must be positive.
//! - An invoice must expire in the future: no zero-duration invoices.
//! - A payment is accepted until `expires_at + grace_window` so a payment that lands in
//!   the last ledger before expiry isn't lost to confirmation lag. The sum is checked;
//!   overflow is an error, not a wrap.
//! - The paid amount must equal the invoice amount exactly.
//! - An invoice can be paid once. Ids can't be reused.
//! - Expiry is permissionless: anyone can expire invoices whose grace window has passed.
//! - Every admin mutation is rejected while paused. Reads and admin handover still work.
#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, Address, BytesN, Env, Vec,
};

pub const USDC_FACTOR: i128 = 10_000_000;
/// Longest grace window the admin can set: one hour.
pub const MAX_GRACE_WINDOW_SECS: u64 = 3_600;
/// Most invoices `batch_expire` will look at in one call, to bound its cost.
pub const MAX_BATCH_EXPIRE: u32 = 50;

const ENTRY_TTL_LEDGERS: u32 = 518_400;
const ENTRY_TTL_THRESHOLD: u32 = ENTRY_TTL_LEDGERS / 2;

#[contracttype]
#[derive(Clone)]
enum DataKey {
    Admin,
    PendingAdmin,
    Paused,
    GraceWindow,
    Invoice(BytesN<16>),
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum InvoiceError {
    Paused = 1,
    NoPendingAdmin = 2,
    AlreadyPaused = 3,
    NotPaused = 4,
    InvalidAmount = 5,
    ExpiryNotInFuture = 6,
    InvoiceExists = 7,
    InvoiceNotFound = 8,
    NotPending = 9,
    InvoiceExpired = 10,
    AmountMismatch = 11,
    GraceWindowTooLong = 12,
    ExpiryOverflow = 13,
    BatchTooLarge = 14,
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvoiceStatus {
    Pending,
    Paid,
    Cancelled,
    Expired,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Invoice {
    pub merchant: Address,
    /// Stroops. 1 USDC = 10_000_000.
    pub amount: i128,
    pub created_at: u64,
    pub expires_at: u64,
    pub status: InvoiceStatus,
    /// Set once paid.
    pub paid_at: Option<u64>,
    /// Hash of the Stellar transaction that paid the invoice.
    pub tx_hash: Option<BytesN<32>>,
}

#[contractevent(topics = ["invoice", "created"])]
pub struct InvoiceCreated {
    #[topic]
    pub id: BytesN<16>,
    #[topic]
    pub merchant: Address,
    pub amount: i128,
    pub expires_at: u64,
}

#[contractevent(topics = ["invoice", "paid"])]
pub struct InvoicePaid {
    #[topic]
    pub id: BytesN<16>,
    pub tx_hash: BytesN<32>,
    pub amount: i128,
    pub paid_at: u64,
}

#[contractevent(topics = ["invoice", "cancelled"])]
pub struct InvoiceCancelled {
    #[topic]
    pub id: BytesN<16>,
}

#[contractevent(topics = ["invoice", "expired"])]
pub struct InvoiceExpired {
    #[topic]
    pub id: BytesN<16>,
}

#[contractevent(topics = ["invoice", "grace_window_set"])]
pub struct GraceWindowSet {
    pub secs: u64,
}

#[contractevent(topics = ["invoice", "admin_proposed"])]
pub struct AdminProposed {
    pub current: Address,
    pub proposed: Address,
}

#[contractevent(topics = ["invoice", "admin_accepted"])]
pub struct AdminAccepted {
    pub previous: Address,
    pub admin: Address,
}

#[contractevent(topics = ["invoice", "paused"])]
pub struct Paused {
    pub admin: Address,
}

#[contractevent(topics = ["invoice", "unpaused"])]
pub struct Unpaused {
    pub admin: Address,
}

#[contract]
pub struct InvoiceContract;

#[contractimpl]
impl InvoiceContract {
    pub fn __constructor(env: Env, admin: Address, grace_window_secs: u64) {
        // Constructors can't return errors; a bad value aborts the deployment.
        assert!(
            grace_window_secs <= MAX_GRACE_WINDOW_SECS,
            "grace window too long"
        );
        let store = env.storage().instance();
        store.set(&DataKey::Admin, &admin);
        store.set(&DataKey::Paused, &false);
        store.set(&DataKey::GraceWindow, &grace_window_secs);
    }

    // ---------------------------------------------------------------- reads

    pub fn get_invoice(env: Env, id: BytesN<16>) -> Result<Invoice, InvoiceError> {
        Self::load(&env, &id)
    }

    pub fn get_invoice_status(env: Env, id: BytesN<16>) -> Result<InvoiceStatus, InvoiceError> {
        Ok(Self::load(&env, &id)?.status)
    }

    pub fn get_grace_window(env: Env) -> u64 {
        env.storage()
            .instance()
            .get(&DataKey::GraceWindow)
            .unwrap_or(0)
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

    // ------------------------------------------------------------- lifecycle

    /// Record a new invoice. `id` is the API's invoice UUID as 16 bytes.
    pub fn create_invoice(
        env: Env,
        id: BytesN<16>,
        merchant: Address,
        amount: i128,
        expires_at: u64,
    ) -> Result<(), InvoiceError> {
        Self::require_admin_unpaused(&env)?;
        if amount <= 0 {
            return Err(InvoiceError::InvalidAmount);
        }
        let now = env.ledger().timestamp();
        if expires_at <= now {
            return Err(InvoiceError::ExpiryNotInFuture);
        }
        let key = DataKey::Invoice(id.clone());
        if env.storage().persistent().has(&key) {
            return Err(InvoiceError::InvoiceExists);
        }
        let invoice = Invoice {
            merchant: merchant.clone(),
            amount,
            created_at: now,
            expires_at,
            status: InvoiceStatus::Pending,
            paid_at: None,
            tx_hash: None,
        };
        Self::save(&env, &id, &invoice);
        InvoiceCreated {
            id,
            merchant,
            amount,
            expires_at,
        }
        .publish(&env);
        Ok(())
    }

    /// Attest that a ledger payment settled this invoice. Called by the reconciler only.
    pub fn mark_paid(
        env: Env,
        id: BytesN<16>,
        tx_hash: BytesN<32>,
        amount_paid: i128,
    ) -> Result<(), InvoiceError> {
        Self::require_admin_unpaused(&env)?;
        let mut invoice = Self::load(&env, &id)?;
        if invoice.status != InvoiceStatus::Pending {
            return Err(InvoiceError::NotPending);
        }
        let now = env.ledger().timestamp();
        if now > Self::payable_until(&env, &invoice)? {
            return Err(InvoiceError::InvoiceExpired);
        }
        if amount_paid != invoice.amount {
            return Err(InvoiceError::AmountMismatch);
        }
        invoice.status = InvoiceStatus::Paid;
        invoice.paid_at = Some(now);
        invoice.tx_hash = Some(tx_hash.clone());
        Self::save(&env, &id, &invoice);
        InvoicePaid {
            id,
            tx_hash,
            amount: amount_paid,
            paid_at: now,
        }
        .publish(&env);
        Ok(())
    }

    pub fn cancel_invoice(env: Env, id: BytesN<16>) -> Result<(), InvoiceError> {
        Self::require_admin_unpaused(&env)?;
        let mut invoice = Self::load(&env, &id)?;
        if invoice.status != InvoiceStatus::Pending {
            return Err(InvoiceError::NotPending);
        }
        invoice.status = InvoiceStatus::Cancelled;
        Self::save(&env, &id, &invoice);
        InvoiceCancelled { id }.publish(&env);
        Ok(())
    }

    /// Expire every listed invoice that is still pending and past its grace window.
    /// Anyone can call this; ids that don't qualify (unknown, not pending, still
    /// payable) are skipped, not errors, so one stale id can't block a batch.
    /// Returns how many were expired.
    pub fn batch_expire(env: Env, ids: Vec<BytesN<16>>) -> Result<u32, InvoiceError> {
        if Self::is_paused(env.clone()) {
            return Err(InvoiceError::Paused);
        }
        if ids.len() > MAX_BATCH_EXPIRE {
            return Err(InvoiceError::BatchTooLarge);
        }
        let now = env.ledger().timestamp();
        let mut expired = 0u32;
        for id in ids.iter() {
            let Ok(mut invoice) = Self::load(&env, &id) else {
                continue;
            };
            if invoice.status != InvoiceStatus::Pending {
                continue;
            }
            if now <= Self::payable_until(&env, &invoice)? {
                continue;
            }
            invoice.status = InvoiceStatus::Expired;
            Self::save(&env, &id, &invoice);
            InvoiceExpired { id }.publish(&env);
            expired += 1;
        }
        Ok(expired)
    }

    // ----------------------------------------------------------------- admin

    pub fn set_grace_window(env: Env, secs: u64) -> Result<(), InvoiceError> {
        Self::require_admin_unpaused(&env)?;
        if secs > MAX_GRACE_WINDOW_SECS {
            return Err(InvoiceError::GraceWindowTooLong);
        }
        env.storage().instance().set(&DataKey::GraceWindow, &secs);
        GraceWindowSet { secs }.publish(&env);
        Ok(())
    }

    pub fn transfer_admin(env: Env, new_admin: Address) -> Result<(), InvoiceError> {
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

    /// Works while paused, so a compromised reconciler key can be rotated during an incident.
    pub fn accept_admin(env: Env) -> Result<(), InvoiceError> {
        let pending: Address = env
            .storage()
            .instance()
            .get(&DataKey::PendingAdmin)
            .ok_or(InvoiceError::NoPendingAdmin)?;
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

    pub fn pause(env: Env) -> Result<(), InvoiceError> {
        let admin = Self::require_admin(&env);
        if Self::is_paused(env.clone()) {
            return Err(InvoiceError::AlreadyPaused);
        }
        env.storage().instance().set(&DataKey::Paused, &true);
        Paused { admin }.publish(&env);
        Ok(())
    }

    pub fn unpause(env: Env) -> Result<(), InvoiceError> {
        let admin = Self::require_admin(&env);
        if !Self::is_paused(env.clone()) {
            return Err(InvoiceError::NotPaused);
        }
        env.storage().instance().set(&DataKey::Paused, &false);
        Unpaused { admin }.publish(&env);
        Ok(())
    }

    // -------------------------------------------------------------- helpers

    fn payable_until(env: &Env, invoice: &Invoice) -> Result<u64, InvoiceError> {
        invoice
            .expires_at
            .checked_add(Self::get_grace_window(env.clone()))
            .ok_or(InvoiceError::ExpiryOverflow)
    }

    fn load(env: &Env, id: &BytesN<16>) -> Result<Invoice, InvoiceError> {
        env.storage()
            .persistent()
            .get(&DataKey::Invoice(id.clone()))
            .ok_or(InvoiceError::InvoiceNotFound)
    }

    fn save(env: &Env, id: &BytesN<16>, invoice: &Invoice) {
        let key = DataKey::Invoice(id.clone());
        let store = env.storage().persistent();
        store.set(&key, invoice);
        store.extend_ttl(&key, ENTRY_TTL_THRESHOLD, ENTRY_TTL_LEDGERS);
    }

    fn read_admin(env: &Env) -> Address {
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

    fn require_admin_unpaused(env: &Env) -> Result<Address, InvoiceError> {
        if Self::is_paused(env.clone()) {
            return Err(InvoiceError::Paused);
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

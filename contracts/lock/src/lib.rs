//! Stargate payment lock.
//!
//! A client locks the full price of a job before work starts. The money leaves this
//! contract in one of these ways, and no other:
//!
//! | From        | Who                         | Result                          |
//! |-------------|-----------------------------|---------------------------------|
//! | any open    | client approves             | all to the freelancer           |
//! | any open    | freelancer refunds          | all to the client               |
//! | `Locked`    | client, after `deliver_by`  | all to the client               |
//! | `Delivered` | anyone, after the review    | all to the freelancer           |
//! | `Disputed`  | referee                     | split as the referee decides    |
//! | `Disputed`  | anyone, after 30 days       | split in half                   |
//!
//! There is no admin, pause or upgrade: whoever deployed this can't move, freeze or
//! redirect a payment. That also means a bug can't be patched in place, so every lock is
//! capped at the `max_amount` fixed at deployment. The number of locks is not capped.
//!
//! Rules:
//! - Amounts are `i128` stroops (1 USDC = 10_000_000).
//! - A lock's key is the hash of its terms. Whoever finds a lock under the key they worked
//!   out themselves knows that exactly those terms are locked, and nobody can occupy the
//!   key without locking the full price for that freelancer. A key is used once.
//! - Deadlines are exact and don't overlap: at any second, a review or a delivery period
//!   is either running or over.
//! - Settling decides who is owed what, then pays. If one side can't receive the token
//!   (say, they removed their trustline), their share waits here for `withdraw` and the
//!   other side is still paid. Only its owner can send it to another address.
//! - A silent referee means an even split. Whoever names the referee must make sure they
//!   act: a side with a weak case does better from silence than from a decision.
#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, token, xdr::ToXdr, Address,
    BytesN, Env,
};

const DAY: u64 = 86_400;
pub const MAX_DELIVERY_SECS: u64 = 60 * DAY;
pub const MIN_DELIVERY_SECS: u64 = DAY;
pub const MIN_REVIEW_SECS: u64 = 3 * DAY;
pub const MAX_REVIEW_SECS: u64 = 14 * DAY;
/// How long the referee has before a disputed payment is split in half.
pub const REFEREE_SECS: u64 = 30 * DAY;

/// 120 days at 5 seconds a ledger: longer than the longest possible lock (104 days).
const ENTRY_TTL_LEDGERS: u32 = 2_073_600;
const INSTANCE_TTL_THRESHOLD: u32 = ENTRY_TTL_LEDGERS / 2;

#[contracttype]
#[derive(Clone)]
enum DataKey {
    Token,
    MaxAmount,
    Lock(BytesN<32>),
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum LockError {
    InvalidAmount = 1,
    AmountTooLarge = 2,
    InvalidDelivery = 3,
    InvalidReview = 4,
    PartiesNotDistinct = 5,
    LockExists = 6,
    LockNotFound = 7,
    /// The lock isn't in a state that allows this.
    WrongStatus = 8,
    /// The deadline for this has passed.
    TooLate = 9,
    /// The deadline that allows this hasn't passed yet.
    TooEarly = 10,
    InvalidSplit = 11,
    NothingToWithdraw = 12,
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LockStatus {
    Locked,
    Delivered,
    Disputed,
    Settled,
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    /// Not settled yet.
    Open,
    Approved,
    /// The client said nothing during the review period.
    Silence,
    Refunded,
    /// Nothing was delivered in time.
    NotDelivered,
    Refereed,
    /// The referee didn't decide in time.
    RefereeSilent,
}

/// What both sides agree on before anything is locked.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Terms {
    /// Tells apart two jobs with the same terms. The API's job UUID as 16 bytes.
    pub id: BytesN<16>,
    pub freelancer: Address,
    pub referee: Address,
    /// Stroops. 1 USDC = 10_000_000.
    pub amount: i128,
    /// Time to deliver, counted from the moment the client locks.
    pub delivery_secs: u64,
    /// Time the client has to object, counted from the delivery.
    pub review_secs: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Lock {
    pub terms: Terms,
    pub client: Address,
    pub locked_at: u64,
    pub deliver_by: u64,
    pub status: LockStatus,
    pub delivered_at: Option<u64>,
    pub disputed_at: Option<u64>,
    pub outcome: Reason,
    /// The freelancer's share once settled. The client's is the rest.
    pub to_freelancer: i128,
    /// Settled but not paid out yet. Zero except when a transfer failed.
    pub freelancer_due: i128,
    pub client_due: i128,
}

#[contractevent(topics = ["lock", "locked"])]
pub struct Locked {
    #[topic]
    pub key: BytesN<32>,
    #[topic]
    pub client: Address,
    #[topic]
    pub freelancer: Address,
    pub amount: i128,
    pub deliver_by: u64,
}

#[contractevent(topics = ["lock", "delivered"])]
pub struct Delivered {
    #[topic]
    pub key: BytesN<32>,
    pub review_ends: u64,
}

#[contractevent(topics = ["lock", "disputed"])]
pub struct Disputed {
    #[topic]
    pub key: BytesN<32>,
    pub referee_ends: u64,
}

#[contractevent(topics = ["lock", "settled"])]
pub struct Settled {
    #[topic]
    pub key: BytesN<32>,
    pub reason: Reason,
    pub to_freelancer: i128,
    pub to_client: i128,
}

/// One transfer out of the contract.
#[contractevent(topics = ["lock", "paid"])]
pub struct Paid {
    #[topic]
    pub key: BytesN<32>,
    #[topic]
    pub to: Address,
    pub amount: i128,
}

#[contract]
pub struct LockContract;

#[contractimpl]
impl LockContract {
    pub fn __constructor(env: Env, token: Address, max_amount: i128) {
        // Constructors can't return errors; a bad value aborts the deployment.
        assert!(max_amount > 0, "max amount must be positive");
        let store = env.storage().instance();
        store.set(&DataKey::Token, &token);
        store.set(&DataKey::MaxAmount, &max_amount);
    }

    // ---------------------------------------------------------------- reads

    pub fn get_lock(env: Env, key: BytesN<32>) -> Result<Lock, LockError> {
        Self::load(&env, &key)
    }

    pub fn token(env: Env) -> Address {
        env.storage().instance().get(&DataKey::Token).unwrap()
    }

    pub fn max_amount(env: Env) -> i128 {
        env.storage().instance().get(&DataKey::MaxAmount).unwrap()
    }

    // ------------------------------------------------------------- lifecycle

    /// The key a lock with these terms has, whether or not it exists yet.
    pub fn key(env: Env, terms: Terms) -> BytesN<32> {
        env.crypto().sha256(&terms.to_xdr(&env)).to_bytes()
    }

    /// Move the full price from the client into the lock. Returns its key.
    pub fn lock(env: Env, client: Address, terms: Terms) -> Result<BytesN<32>, LockError> {
        client.require_auth();
        if terms.amount <= 0 {
            return Err(LockError::InvalidAmount);
        }
        if terms.amount > Self::max_amount(env.clone()) {
            return Err(LockError::AmountTooLarge);
        }
        if !(MIN_DELIVERY_SECS..=MAX_DELIVERY_SECS).contains(&terms.delivery_secs) {
            return Err(LockError::InvalidDelivery);
        }
        if !(MIN_REVIEW_SECS..=MAX_REVIEW_SECS).contains(&terms.review_secs) {
            return Err(LockError::InvalidReview);
        }
        let this = env.current_contract_address();
        if client == terms.freelancer
            || client == terms.referee
            || terms.freelancer == terms.referee
            || client == this
            || terms.freelancer == this
        {
            return Err(LockError::PartiesNotDistinct);
        }
        let key = Self::key(env.clone(), terms.clone());
        if env.storage().persistent().has(&DataKey::Lock(key.clone())) {
            return Err(LockError::LockExists);
        }
        let now = env.ledger().timestamp();
        let lock = Lock {
            client: client.clone(),
            locked_at: now,
            deliver_by: now + terms.delivery_secs,
            status: LockStatus::Locked,
            delivered_at: None,
            disputed_at: None,
            outcome: Reason::Open,
            to_freelancer: 0,
            freelancer_due: 0,
            client_due: 0,
            terms,
        };
        Self::save(&env, &key, &lock);
        let amount = lock.terms.amount;
        token::Client::new(&env, &Self::token(env.clone())).transfer(&client, &this, &amount);
        Locked {
            key: key.clone(),
            client,
            freelancer: lock.terms.freelancer,
            amount,
            deliver_by: lock.deliver_by,
        }
        .publish(&env);
        Ok(key)
    }

    /// The freelancer says the work is done. Starts the client's review period.
    pub fn deliver(env: Env, key: BytesN<32>) -> Result<(), LockError> {
        let mut lock = Self::load(&env, &key)?;
        lock.terms.freelancer.require_auth();
        Self::expect(&lock, LockStatus::Locked)?;
        let now = env.ledger().timestamp();
        if now >= lock.deliver_by {
            return Err(LockError::TooLate);
        }
        lock.status = LockStatus::Delivered;
        lock.delivered_at = Some(now);
        Self::save(&env, &key, &lock);
        Delivered {
            key,
            review_ends: now + lock.terms.review_secs,
        }
        .publish(&env);
        Ok(())
    }

    /// The client is happy. Works at any time before settlement, even during a dispute.
    pub fn approve(env: Env, key: BytesN<32>) -> Result<(), LockError> {
        let lock = Self::load(&env, &key)?;
        lock.client.require_auth();
        let amount = lock.terms.amount;
        Self::settle(&env, key, lock, Reason::Approved, amount)
    }

    /// The freelancer gives the money back.
    pub fn refund(env: Env, key: BytesN<32>) -> Result<(), LockError> {
        let lock = Self::load(&env, &key)?;
        lock.terms.freelancer.require_auth();
        Self::settle(&env, key, lock, Reason::Refunded, 0)
    }

    /// The client takes the money back because nothing was delivered in time.
    pub fn reclaim(env: Env, key: BytesN<32>) -> Result<(), LockError> {
        let lock = Self::load(&env, &key)?;
        lock.client.require_auth();
        Self::expect(&lock, LockStatus::Locked)?;
        if env.ledger().timestamp() < lock.deliver_by {
            return Err(LockError::TooEarly);
        }
        Self::settle(&env, key, lock, Reason::NotDelivered, 0)
    }

    /// The client stops the clock because something is wrong with the delivery.
    pub fn dispute(env: Env, key: BytesN<32>) -> Result<(), LockError> {
        let mut lock = Self::load(&env, &key)?;
        lock.client.require_auth();
        let now = env.ledger().timestamp();
        if now >= Self::review_ends(&lock)? {
            return Err(LockError::TooLate);
        }
        lock.status = LockStatus::Disputed;
        lock.disputed_at = Some(now);
        Self::save(&env, &key, &lock);
        Disputed {
            key,
            referee_ends: now + REFEREE_SECS,
        }
        .publish(&env);
        Ok(())
    }

    /// The review period passed without a word from the client: the freelancer is paid.
    /// Anyone can call this, since the money can only go to the freelancer.
    pub fn claim(env: Env, key: BytesN<32>) -> Result<(), LockError> {
        let lock = Self::load(&env, &key)?;
        if env.ledger().timestamp() < Self::review_ends(&lock)? {
            return Err(LockError::TooEarly);
        }
        let amount = lock.terms.amount;
        Self::settle(&env, key, lock, Reason::Silence, amount)
    }

    /// The referee ends a dispute. The client gets whatever the freelancer doesn't.
    pub fn resolve(env: Env, key: BytesN<32>, to_freelancer: i128) -> Result<(), LockError> {
        let lock = Self::load(&env, &key)?;
        lock.terms.referee.require_auth();
        if env.ledger().timestamp() >= Self::referee_ends(&lock)? {
            return Err(LockError::TooLate);
        }
        if !(0..=lock.terms.amount).contains(&to_freelancer) {
            return Err(LockError::InvalidSplit);
        }
        Self::settle(&env, key, lock, Reason::Refereed, to_freelancer)
    }

    /// The referee never decided: split in half, so the money can't be stuck. Anyone can
    /// call this.
    pub fn split(env: Env, key: BytesN<32>) -> Result<(), LockError> {
        let lock = Self::load(&env, &key)?;
        if env.ledger().timestamp() < Self::referee_ends(&lock)? {
            return Err(LockError::TooEarly);
        }
        let half = lock.terms.amount / 2;
        Self::settle(&env, key, lock, Reason::RefereeSilent, half)
    }

    /// Try again to pay a settled share that couldn't be delivered. Anyone can call this;
    /// the money only goes to whoever it was settled on.
    pub fn withdraw(env: Env, key: BytesN<32>) -> Result<(), LockError> {
        let mut lock = Self::load(&env, &key)?;
        Self::expect(&lock, LockStatus::Settled)?;
        let owed = lock.freelancer_due + lock.client_due;
        Self::pay(&env, &key, &mut lock);
        if lock.freelancer_due + lock.client_due == owed {
            return Err(LockError::NothingToWithdraw);
        }
        Ok(())
    }

    /// Send your own settled share somewhere else, for when your address can't receive the
    /// token any more. `owner` is the client or the freelancer, and must sign.
    pub fn withdraw_to(
        env: Env,
        key: BytesN<32>,
        owner: Address,
        to: Address,
    ) -> Result<(), LockError> {
        owner.require_auth();
        let mut lock = Self::load(&env, &key)?;
        let due = if owner == lock.terms.freelancer {
            core::mem::take(&mut lock.freelancer_due)
        } else if owner == lock.client {
            core::mem::take(&mut lock.client_due)
        } else {
            0
        };
        if due == 0 || to == env.current_contract_address() {
            return Err(LockError::NothingToWithdraw);
        }
        Self::save(&env, &key, &lock);
        // An error undoes everything above, so the share stays where it was.
        if !Self::send(&env, &key, &to, due) {
            return Err(LockError::NothingToWithdraw);
        }
        Ok(())
    }

    // -------------------------------------------------------------- internal

    fn load(env: &Env, key: &BytesN<32>) -> Result<Lock, LockError> {
        env.storage()
            .persistent()
            .get(&DataKey::Lock(key.clone()))
            .ok_or(LockError::LockNotFound)
    }

    fn save(env: &Env, key: &BytesN<32>, lock: &Lock) {
        let entry = DataKey::Lock(key.clone());
        let store = env.storage();
        store.persistent().set(&entry, lock);
        store
            .persistent()
            .extend_ttl(&entry, ENTRY_TTL_LEDGERS, ENTRY_TTL_LEDGERS);
        store
            .instance()
            .extend_ttl(INSTANCE_TTL_THRESHOLD, ENTRY_TTL_LEDGERS);
    }

    fn expect(lock: &Lock, status: LockStatus) -> Result<(), LockError> {
        if lock.status != status {
            return Err(LockError::WrongStatus);
        }
        Ok(())
    }

    /// First second at which silence counts as approval.
    fn review_ends(lock: &Lock) -> Result<u64, LockError> {
        Self::expect(lock, LockStatus::Delivered)?;
        let from = lock.delivered_at.ok_or(LockError::WrongStatus)?;
        Ok(from + lock.terms.review_secs)
    }

    /// First second at which the referee can no longer decide.
    fn referee_ends(lock: &Lock) -> Result<u64, LockError> {
        Self::expect(lock, LockStatus::Disputed)?;
        Ok(lock.disputed_at.ok_or(LockError::WrongStatus)? + REFEREE_SECS)
    }

    fn settle(
        env: &Env,
        key: BytesN<32>,
        mut lock: Lock,
        reason: Reason,
        to_freelancer: i128,
    ) -> Result<(), LockError> {
        if lock.status == LockStatus::Settled {
            return Err(LockError::WrongStatus);
        }
        lock.status = LockStatus::Settled;
        lock.outcome = reason;
        lock.to_freelancer = to_freelancer;
        lock.freelancer_due = to_freelancer;
        lock.client_due = lock.terms.amount - to_freelancer;
        Settled {
            key: key.clone(),
            reason,
            to_freelancer,
            to_client: lock.client_due,
        }
        .publish(env);
        Self::pay(env, &key, &mut lock);
        Ok(())
    }

    /// Pays what is due and saves. State is written before each transfer.
    fn pay(env: &Env, key: &BytesN<32>, lock: &mut Lock) {
        let freelancer = lock.terms.freelancer.clone();
        let client = lock.client.clone();
        let due = core::mem::take(&mut lock.freelancer_due);
        Self::save(env, key, lock);
        if !Self::send(env, key, &freelancer, due) {
            lock.freelancer_due = due;
        }
        let due = core::mem::take(&mut lock.client_due);
        Self::save(env, key, lock);
        if !Self::send(env, key, &client, due) {
            lock.client_due = due;
            Self::save(env, key, lock);
        }
    }

    fn send(env: &Env, key: &BytesN<32>, to: &Address, amount: i128) -> bool {
        if amount == 0 {
            return true;
        }
        let token = token::Client::new(env, &Self::token(env.clone()));
        let sent = matches!(
            token.try_transfer(&env.current_contract_address(), to, &amount),
            Ok(Ok(()))
        );
        if sent {
            Paid {
                key: key.clone(),
                to: to.clone(),
                amount,
            }
            .publish(env);
        }
        sent
    }
}

#[cfg(test)]
mod test;

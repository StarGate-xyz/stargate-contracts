extern crate std;

use super::*;
use soroban_sdk::testutils::storage::Persistent as _;
use soroban_sdk::testutils::{Address as _, Ledger as _, MockAuth, MockAuthInvoke};
use soroban_sdk::token::{StellarAssetClient, TokenClient};
use soroban_sdk::{Env, IntoVal};

const NOW: u64 = 1_000_000;
const PRICE: i128 = 800 * 10_000_000;
const MAX: i128 = 1_000 * 10_000_000;
const WEEK: u64 = 7 * DAY;

struct Setup {
    env: Env,
    token: Address,
    client: Address,
    freelancer: Address,
    referee: Address,
    c: LockContractClient<'static>,
    terms: Terms,
    key: BytesN<32>,
}

fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(NOW);
    let issuer = Address::generate(&env);
    let asset = env.register_stellar_asset_contract_v2(issuer);
    // Lets a test stop one side from receiving, as a removed trustline would.
    asset
        .issuer()
        .set_flag(soroban_sdk::testutils::IssuerFlags::RevocableFlag);
    let token = asset.address();
    let client = Address::generate(&env);
    StellarAssetClient::new(&env, &token).mint(&client, &(2 * PRICE));
    let c = LockContractClient::new(&env, &env.register(LockContract, (&token, MAX)));
    let (freelancer, referee) = (Address::generate(&env), Address::generate(&env));
    let terms = Terms {
        id: BytesN::from_array(&env, &[7; 16]),
        freelancer: freelancer.clone(),
        referee: referee.clone(),
        amount: PRICE,
        delivery_secs: WEEK,
        review_secs: WEEK,
    };
    Setup {
        token,
        client,
        freelancer,
        referee,
        key: c.key(&terms),
        terms,
        c,
        env,
    }
}

impl Setup {
    fn lock(&self) {
        assert_eq!(self.c.lock(&self.client, &self.terms), self.key);
    }
    fn delivered(&self) {
        self.lock();
        self.c.deliver(&self.key);
    }
    fn disputed(&self) {
        self.delivered();
        self.c.dispute(&self.key);
    }
    fn at(&self, t: u64) {
        self.env.ledger().set_timestamp(t);
    }
    fn balance(&self, who: &Address) -> i128 {
        TokenClient::new(&self.env, &self.token).balance(who)
    }
    /// (freelancer, client beyond what they kept, contract)
    fn money(&self) -> (i128, i128, i128) {
        (
            self.balance(&self.freelancer),
            self.balance(&self.client) - PRICE,
            self.balance(&self.c.address),
        )
    }
    fn can_receive(&self, who: &Address, yes: bool) {
        StellarAssetClient::new(&self.env, &self.token).set_authorized(who, &yes);
    }
    fn settled(&self) -> Reason {
        self.c.get_lock(&self.key).outcome
    }
}

// ----------------------------------------------------------------- locking

#[test]
fn locking_moves_the_money_and_records_the_terms() {
    let s = setup();
    s.lock();
    assert_eq!(s.money(), (0, 0, PRICE));
    let l = s.c.get_lock(&s.key);
    assert_eq!((l.status, l.locked_at), (LockStatus::Locked, NOW));
    assert_eq!((l.deliver_by, l.client), (NOW + WEEK, s.client));
    assert_eq!(l.terms, s.terms);
}

#[test]
fn a_key_locks_once_even_after_it_settles() {
    let s = setup();
    s.lock();
    let again = || s.c.try_lock(&s.client, &s.terms);
    assert_eq!(again(), Err(Ok(LockError::LockExists)));
    s.c.approve(&s.key);
    assert_eq!(again(), Err(Ok(LockError::LockExists)));
    assert_eq!(s.money(), (PRICE, 0, 0));
}

#[test]
fn a_key_belongs_to_its_terms() {
    let s = setup();
    let other = Address::generate(&s.env);
    let change: [fn(&mut Terms, &Address); 6] = [
        |t, o| t.id = BytesN::from_array(o.env(), &[8; 16]),
        |t, o| t.freelancer = o.clone(),
        |t, o| t.referee = o.clone(),
        |t, _| t.amount = 1,
        |t, _| t.delivery_secs = DAY,
        |t, _| t.review_secs = MIN_REVIEW_SECS,
    ];
    for f in change {
        let mut t = s.terms.clone();
        f(&mut t, &other);
        assert_ne!(s.c.key(&t), s.key);
    }
    // Someone gets there first with the same id and a tiny amount: the real key stays free.
    let mut cheap = s.terms.clone();
    cheap.amount = 1;
    s.c.lock(&s.client, &cheap);
    s.lock();
    assert_eq!(s.c.get_lock(&s.key).terms.amount, PRICE);
}

/// The API works out keys itself. If this changes, `lockKey` in the backend must too.
#[test]
fn the_key_is_the_sha256_of_the_terms_as_xdr() {
    let s = setup();
    let xdr: soroban_sdk::Bytes = s.terms.clone().to_xdr(&s.env);
    assert_eq!(s.key, s.env.crypto().sha256(&xdr).to_bytes());
}

#[test]
fn bad_terms_are_refused_and_nothing_moves() {
    let s = setup();
    let with = |f: &dyn Fn(&mut Terms)| {
        let mut t = s.terms.clone();
        f(&mut t);
        s.c.try_lock(&s.client, &t).unwrap_err().unwrap()
    };
    for bad in [0, -1, i128::MIN] {
        assert_eq!(with(&|t| t.amount = bad), LockError::InvalidAmount);
    }
    assert_eq!(with(&|t| t.amount = MAX + 1), LockError::AmountTooLarge);
    for bad in [0, MIN_DELIVERY_SECS - 1, MAX_DELIVERY_SECS + 1, u64::MAX] {
        assert_eq!(with(&|t| t.delivery_secs = bad), LockError::InvalidDelivery);
    }
    for bad in [0, MIN_REVIEW_SECS - 1, MAX_REVIEW_SECS + 1, u64::MAX] {
        assert_eq!(with(&|t| t.review_secs = bad), LockError::InvalidReview);
    }
    let same = LockError::PartiesNotDistinct;
    assert_eq!(with(&|t| t.freelancer = s.client.clone()), same);
    assert_eq!(with(&|t| t.referee = s.client.clone()), same);
    assert_eq!(with(&|t| t.referee = s.freelancer.clone()), same);
    assert_eq!(with(&|t| t.freelancer = s.c.address.clone()), same);
    assert_eq!(s.money(), (0, PRICE, 0));
}

#[test]
fn a_client_without_enough_money_locks_nothing() {
    let s = setup();
    let poor = Address::generate(&s.env);
    assert!(s.c.try_lock(&poor, &s.terms).is_err());
    assert_eq!(s.c.try_get_lock(&s.key), Err(Ok(LockError::LockNotFound)));
}

// ------------------------------------------------------------- happy endings

#[test]
fn approval_pays_the_freelancer_from_every_open_state() {
    for prepare in [Setup::lock, Setup::delivered, Setup::disputed] {
        let s = setup();
        prepare(&s);
        s.c.approve(&s.key);
        assert_eq!(s.money(), (PRICE, 0, 0));
        assert_eq!(s.settled(), Reason::Approved);
    }
}

#[test]
fn a_freelancer_can_give_the_money_back_from_every_open_state() {
    for prepare in [Setup::lock, Setup::delivered, Setup::disputed] {
        let s = setup();
        prepare(&s);
        s.c.refund(&s.key);
        assert_eq!(s.money(), (0, PRICE, 0));
        assert_eq!(s.settled(), Reason::Refunded);
    }
}

#[test]
fn silence_pays_the_freelancer_and_needs_no_signature() {
    let s = setup();
    s.delivered();
    s.at(NOW + WEEK - 1);
    assert_eq!(s.c.try_claim(&s.key), Err(Ok(LockError::TooEarly)));
    s.at(NOW + WEEK);
    s.env.set_auths(&[]);
    s.c.claim(&s.key);
    assert_eq!(s.money(), (PRICE, 0, 0));
    assert_eq!(s.settled(), Reason::Silence);
}

// ---------------------------------------------------------------- deadlines

#[test]
fn the_client_gets_the_money_back_if_nothing_arrives() {
    let s = setup();
    s.lock();
    s.at(NOW + WEEK - 1);
    assert_eq!(s.c.try_reclaim(&s.key), Err(Ok(LockError::TooEarly)));
    s.at(NOW + WEEK);
    assert_eq!(s.c.try_deliver(&s.key), Err(Ok(LockError::TooLate)));
    s.c.reclaim(&s.key);
    assert_eq!(s.money(), (0, PRICE, 0));
    assert_eq!(s.settled(), Reason::NotDelivered);
}

#[test]
fn silence_only_counts_after_a_delivery() {
    let s = setup();
    s.lock();
    s.at(NOW + 100 * DAY);
    assert_eq!(s.c.try_claim(&s.key), Err(Ok(LockError::WrongStatus)));
}

#[test]
fn delivery_ends_the_right_to_reclaim() {
    let s = setup();
    s.lock();
    s.at(NOW + WEEK - 1);
    s.c.deliver(&s.key);
    s.at(NOW + WEEK);
    assert_eq!(s.c.try_reclaim(&s.key), Err(Ok(LockError::WrongStatus)));
}

#[test]
fn a_dispute_stops_the_clock_until_the_last_second() {
    let s = setup();
    s.delivered();
    s.at(NOW + WEEK - 1);
    s.c.dispute(&s.key);
    s.at(NOW + 2 * WEEK);
    assert_eq!(s.c.try_claim(&s.key), Err(Ok(LockError::WrongStatus)));

    let s = setup();
    s.delivered();
    s.at(NOW + WEEK);
    assert_eq!(s.c.try_dispute(&s.key), Err(Ok(LockError::TooLate)));
}

#[test]
fn only_a_delivery_can_be_disputed_and_only_once() {
    let s = setup();
    s.lock();
    assert_eq!(s.c.try_dispute(&s.key), Err(Ok(LockError::WrongStatus)));
    s.c.deliver(&s.key);
    s.c.dispute(&s.key);
    assert_eq!(s.c.try_dispute(&s.key), Err(Ok(LockError::WrongStatus)));
    assert_eq!(s.c.try_deliver(&s.key), Err(Ok(LockError::WrongStatus)));
}

// ----------------------------------------------------------------- disputes

#[test]
fn the_referee_can_split_any_way_but_not_create_money() {
    for share in [0, 1, PRICE / 3, PRICE] {
        let s = setup();
        s.disputed();
        for bad in [-1, PRICE + 1, i128::MIN, i128::MAX] {
            assert_eq!(
                s.c.try_resolve(&s.key, &bad),
                Err(Ok(LockError::InvalidSplit))
            );
        }
        s.c.resolve(&s.key, &share);
        assert_eq!(s.money(), (share, PRICE - share, 0));
        assert_eq!(s.settled(), Reason::Refereed);
        assert_eq!(s.c.get_lock(&s.key).to_freelancer, share);
    }
}

#[test]
fn the_referee_has_no_power_without_a_dispute() {
    let s = setup();
    s.lock();
    assert_eq!(s.c.try_resolve(&s.key, &0), Err(Ok(LockError::WrongStatus)));
    s.c.deliver(&s.key);
    assert_eq!(s.c.try_resolve(&s.key, &0), Err(Ok(LockError::WrongStatus)));
}

#[test]
fn a_silent_referee_cannot_strand_the_money() {
    let s = setup();
    s.disputed();
    s.at(NOW + REFEREE_SECS - 1);
    assert_eq!(s.c.try_split(&s.key), Err(Ok(LockError::TooEarly)));
    s.at(NOW + REFEREE_SECS);
    assert_eq!(s.c.try_resolve(&s.key, &PRICE), Err(Ok(LockError::TooLate)));
    s.env.set_auths(&[]);
    s.c.split(&s.key);
    assert_eq!(s.money(), (PRICE / 2, PRICE / 2, 0));
}

#[test]
fn an_odd_amount_splits_without_losing_a_stroop() {
    let mut s = setup();
    s.terms.amount = 7;
    s.key = s.c.lock(&s.client, &s.terms);
    s.c.deliver(&s.key);
    s.c.dispute(&s.key);
    s.at(NOW + REFEREE_SECS);
    s.c.split(&s.key);
    assert_eq!(s.money(), (3, PRICE - 3, 0));
}

// ------------------------------------------------------------- after settling

#[test]
fn nothing_pays_twice() {
    let s = setup();
    s.disputed();
    s.c.resolve(&s.key, &(PRICE / 2));
    let after = s.money();
    s.at(NOW + 365 * DAY);
    let wrong = Err(Ok(LockError::WrongStatus));
    assert_eq!(s.c.try_approve(&s.key), wrong);
    assert_eq!(s.c.try_refund(&s.key), wrong);
    assert_eq!(s.c.try_reclaim(&s.key), wrong);
    assert_eq!(s.c.try_claim(&s.key), wrong);
    assert_eq!(s.c.try_split(&s.key), wrong);
    assert_eq!(s.c.try_resolve(&s.key, &PRICE), wrong);
    assert_eq!(s.c.try_deliver(&s.key), wrong);
    assert_eq!(s.c.try_dispute(&s.key), wrong);
    assert_eq!(
        s.c.try_withdraw(&s.key),
        Err(Ok(LockError::NothingToWithdraw))
    );
    assert_eq!(s.money(), after);
}

#[test]
fn one_side_that_cannot_receive_does_not_block_the_other() {
    for (blocked_is_client, before) in [(true, (PRICE / 4, 0)), (false, (0, PRICE * 3 / 4))] {
        let s = setup();
        s.disputed();
        let blocked = if blocked_is_client {
            &s.client
        } else {
            &s.freelancer
        };
        s.can_receive(blocked, false);
        s.c.resolve(&s.key, &(PRICE / 4));
        let (f, c, held) = s.money();
        assert_eq!((f, c), before);
        assert_eq!(held, PRICE - f - c);
        assert_eq!(
            s.c.try_withdraw(&s.key),
            Err(Ok(LockError::NothingToWithdraw))
        );
        s.can_receive(blocked, true);
        s.env.set_auths(&[]);
        s.c.withdraw(&s.key);
        assert_eq!(s.money(), (PRICE / 4, PRICE * 3 / 4, 0));
        assert!(s.c.try_withdraw(&s.key).is_err());
    }
}

#[test]
fn only_its_owner_can_redirect_a_stuck_share() {
    let s = setup();
    s.disputed();
    s.can_receive(&s.freelancer, false);
    s.c.resolve(&s.key, &(PRICE / 4));
    let (other, thief) = (Address::generate(&s.env), Address::generate(&s.env));
    let nothing = Err(Ok(LockError::NothingToWithdraw));
    assert_eq!(s.c.try_withdraw_to(&s.key, &thief, &thief), nothing);
    assert_eq!(s.c.try_withdraw_to(&s.key, &s.client, &s.client), nothing);
    let own = s.c.address.clone();
    assert_eq!(s.c.try_withdraw_to(&s.key, &s.freelancer, &own), nothing);
    s.can_receive(&other, false);
    assert_eq!(s.c.try_withdraw_to(&s.key, &s.freelancer, &other), nothing);
    s.can_receive(&other, true);
    s.env.set_auths(&[]);
    assert!(s.c.try_withdraw_to(&s.key, &s.freelancer, &other).is_err());
    assert_eq!(s.balance(&s.c.address), PRICE / 4);
    s.env.mock_all_auths();
    s.c.withdraw_to(&s.key, &s.freelancer, &other);
    assert_eq!((s.balance(&other), s.balance(&s.c.address)), (PRICE / 4, 0));
    assert_eq!(s.c.try_withdraw_to(&s.key, &s.freelancer, &other), nothing);
}

#[test]
fn a_redirected_share_cannot_be_taken_twice_from_other_peoples_money() {
    for pick in [
        |s: &Setup| s.freelancer.clone(),
        |s: &Setup| s.client.clone(),
    ] {
        let s = setup();
        s.disputed();
        let mut t = s.terms.clone();
        t.id = BytesN::from_array(&s.env, &[8; 16]);
        s.c.lock(&s.client, &t);
        let owner = pick(&s);
        s.can_receive(&owner, false);
        s.c.resolve(&s.key, &(PRICE / 2));
        let to = Address::generate(&s.env);
        s.c.withdraw_to(&s.key, &owner, &to);
        let again = s.c.try_withdraw_to(&s.key, &owner, &to);
        assert_eq!(again, Err(Ok(LockError::NothingToWithdraw)));
        s.can_receive(&owner, true);
        assert!(s.c.try_withdraw(&s.key).is_err());
        assert_eq!(s.balance(&to), PRICE / 2);
        assert_eq!(s.balance(&s.c.address), PRICE);
    }
}

#[test]
fn an_unsettled_lock_has_nothing_to_withdraw() {
    let s = setup();
    s.disputed();
    assert_eq!(s.c.try_withdraw(&s.key), Err(Ok(LockError::WrongStatus)));
    assert_eq!(
        s.c.try_withdraw_to(&s.key, &s.freelancer, &s.freelancer),
        Err(Ok(LockError::NothingToWithdraw))
    );
}

#[test]
fn locks_do_not_share_money() {
    let s = setup();
    s.lock();
    let mut t = s.terms.clone();
    t.id = BytesN::from_array(&s.env, &[8; 16]);
    let other = s.c.lock(&s.client, &t);
    s.c.approve(&s.key);
    assert_eq!(s.balance(&s.c.address), PRICE);
    s.c.refund(&other);
    assert_eq!(s.money(), (PRICE, 0, 0));
}

// ------------------------------------------------------------ authorisation

#[test]
fn each_action_needs_its_own_party() {
    let s = setup();
    s.disputed();
    // `who` signs `f` and nothing else is signed.
    let as_party = |who: &Address, f: &'static str| {
        let args = if f == "resolve" {
            (&s.key, PRICE).into_val(&s.env)
        } else {
            (&s.key,).into_val(&s.env)
        };
        s.env.mock_auths(&[MockAuth {
            address: who,
            invoke: &MockAuthInvoke {
                contract: &s.c.address,
                fn_name: f,
                args,
                sub_invokes: &[],
            },
        }]);
        match f {
            "approve" => s.c.try_approve(&s.key).is_ok(),
            "refund" => s.c.try_refund(&s.key).is_ok(),
            _ => s.c.try_resolve(&s.key, &PRICE).is_ok(),
        }
    };
    let outsider = Address::generate(&s.env);
    for (f, allowed) in [
        ("approve", &s.client),
        ("refund", &s.freelancer),
        ("resolve", &s.referee),
    ] {
        for who in [&s.client, &s.freelancer, &s.referee, &outsider] {
            if who != allowed {
                assert!(!as_party(who, f), "{f} by the wrong party");
            }
        }
    }
    assert_eq!(s.balance(&s.c.address), PRICE);
    assert!(as_party(&s.referee, "resolve"));
}

#[test]
fn unsigned_calls_are_refused() {
    let s = setup();
    s.env.set_auths(&[]);
    assert!(s.c.try_lock(&s.client, &s.terms).is_err());
    s.env.mock_all_auths();
    s.lock();
    s.env.set_auths(&[]);
    assert!(s.c.try_deliver(&s.key).is_err());
    s.at(NOW + WEEK);
    assert!(s.c.try_reclaim(&s.key).is_err());
    s.at(NOW);
    s.env.mock_all_auths();
    s.c.deliver(&s.key);
    s.env.set_auths(&[]);
    assert!(s.c.try_dispute(&s.key).is_err());
    assert_eq!(s.balance(&s.c.address), PRICE);
}

// ------------------------------------------------------------------ storage

#[test]
fn a_lock_outlives_its_longest_possible_life() {
    let s = setup();
    s.lock();
    let ttl = s.env.as_contract(&s.c.address, || {
        s.env
            .storage()
            .persistent()
            .get_ttl(&DataKey::Lock(s.key.clone()))
    });
    let longest = (MAX_DELIVERY_SECS + MAX_REVIEW_SECS + REFEREE_SECS) / 5;
    assert!(u64::from(ttl) > longest);
}

#[test]
#[should_panic(expected = "max amount must be positive")]
fn a_zero_cap_cannot_be_deployed() {
    let env = Env::default();
    env.register(LockContract, (Address::generate(&env), 0i128));
}

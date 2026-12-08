extern crate std;

use super::*;
use soroban_sdk::testutils::{Address as _, Events as _, Ledger as _};
use soroban_sdk::{vec, Env};

const NOW: u64 = 1_000_000;
const GRACE: u64 = 60;
const TEN_USDC: i128 = 10 * USDC_FACTOR;

struct Setup {
    env: Env,
    admin: Address,
    merchant: Address,
    client: InvoiceContractClient<'static>,
}

fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(NOW);
    let admin = Address::generate(&env);
    let merchant = Address::generate(&env);
    let contract = env.register(InvoiceContract, (&admin, GRACE));
    let client = InvoiceContractClient::new(&env, &contract);
    Setup {
        env,
        admin,
        merchant,
        client,
    }
}

fn id(env: &Env, n: u8) -> BytesN<16> {
    BytesN::from_array(env, &[n; 16])
}

fn tx(env: &Env, n: u8) -> BytesN<32> {
    BytesN::from_array(env, &[n; 32])
}

impl Setup {
    /// Creates invoice `n` for TEN_USDC, expiring in an hour.
    fn create(&self, n: u8) -> BytesN<16> {
        let i = id(&self.env, n);
        self.client
            .create_invoice(&i, &self.merchant, &TEN_USDC, &(NOW + 3_600));
        i
    }
}

// ---------------------------------------------------------------- creation

#[test]
fn create_records_a_pending_invoice() {
    let s = setup();
    let i = s.create(1);
    let inv = s.client.get_invoice(&i);
    assert_eq!(inv.merchant, s.merchant);
    assert_eq!(inv.amount, TEN_USDC);
    assert_eq!(inv.created_at, NOW);
    assert_eq!(inv.expires_at, NOW + 3_600);
    assert_eq!(inv.status, InvoiceStatus::Pending);
    assert_eq!(inv.paid_at, None);
    assert_eq!(inv.tx_hash, None);
    assert_eq!(s.client.get_invoice_status(&i), InvoiceStatus::Pending);
}

#[test]
fn create_rejects_non_positive_amounts() {
    let s = setup();
    for amount in [0i128, -1, i128::MIN] {
        assert_eq!(
            s.client
                .try_create_invoice(&id(&s.env, 1), &s.merchant, &amount, &(NOW + 10)),
            Err(Ok(InvoiceError::InvalidAmount))
        );
    }
}

#[test]
fn create_accepts_one_stroop() {
    let s = setup();
    s.client
        .create_invoice(&id(&s.env, 1), &s.merchant, &1, &(NOW + 10));
}

#[test]
fn create_rejects_zero_duration_and_past_expiry() {
    let s = setup();
    for expires_at in [NOW, NOW - 1, 0] {
        assert_eq!(
            s.client
                .try_create_invoice(&id(&s.env, 1), &s.merchant, &TEN_USDC, &expires_at),
            Err(Ok(InvoiceError::ExpiryNotInFuture))
        );
    }
}

#[test]
fn create_rejects_duplicate_ids_in_any_state() {
    let s = setup();
    let i = s.create(1);
    assert_eq!(
        s.client
            .try_create_invoice(&i, &s.merchant, &TEN_USDC, &(NOW + 10)),
        Err(Ok(InvoiceError::InvoiceExists))
    );
    s.client.cancel_invoice(&i);
    // Still can't reuse a cancelled id.
    assert_eq!(
        s.client
            .try_create_invoice(&i, &s.merchant, &TEN_USDC, &(NOW + 10)),
        Err(Ok(InvoiceError::InvoiceExists))
    );
}

#[test]
fn reads_of_unknown_invoice_fail_cleanly() {
    let s = setup();
    let i = id(&s.env, 9);
    assert_eq!(
        s.client.try_get_invoice(&i),
        Err(Ok(InvoiceError::InvoiceNotFound))
    );
    assert_eq!(
        s.client.try_get_invoice_status(&i),
        Err(Ok(InvoiceError::InvoiceNotFound))
    );
}

// ------------------------------------------------------------------ payment

#[test]
fn mark_paid_records_tx_and_time() {
    let s = setup();
    let i = s.create(1);
    s.env.ledger().set_timestamp(NOW + 100);
    s.client.mark_paid(&i, &tx(&s.env, 7), &TEN_USDC);
    let inv = s.client.get_invoice(&i);
    assert_eq!(inv.status, InvoiceStatus::Paid);
    assert_eq!(inv.paid_at, Some(NOW + 100));
    assert_eq!(inv.tx_hash, Some(tx(&s.env, 7)));
}

#[test]
fn mark_paid_requires_admin_auth() {
    let s = setup();
    let i = s.create(1);
    s.client.mark_paid(&i, &tx(&s.env, 1), &TEN_USDC);
    let auths = s.env.auths();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0].0, s.admin);
}

#[test]
fn mark_paid_rejected_without_auth() {
    let env = Env::default();
    env.ledger().set_timestamp(NOW);
    let admin = Address::generate(&env);
    let contract = env.register(InvoiceContract, (&admin, GRACE));
    let client = InvoiceContractClient::new(&env, &contract);
    let i = id(&env, 1);
    assert!(client.try_mark_paid(&i, &tx(&env, 1), &TEN_USDC).is_err());
    let merchant = Address::generate(&env);
    assert!(client
        .try_create_invoice(&i, &merchant, &TEN_USDC, &(NOW + 10))
        .is_err());
    assert!(client.try_cancel_invoice(&i).is_err());
    assert!(client.try_set_grace_window(&0).is_err());
    assert!(client.try_pause().is_err());
}

#[test]
fn duplicate_payment_is_rejected() {
    let s = setup();
    let i = s.create(1);
    s.client.mark_paid(&i, &tx(&s.env, 1), &TEN_USDC);
    assert_eq!(
        s.client.try_mark_paid(&i, &tx(&s.env, 2), &TEN_USDC),
        Err(Ok(InvoiceError::NotPending))
    );
    // The first payment's record is untouched.
    assert_eq!(s.client.get_invoice(&i).tx_hash, Some(tx(&s.env, 1)));
}

#[test]
fn amount_must_match_exactly_to_the_stroop() {
    let s = setup();
    let i = s.create(1);
    for paid in [TEN_USDC - 1, TEN_USDC + 1, 0, -TEN_USDC] {
        assert_eq!(
            s.client.try_mark_paid(&i, &tx(&s.env, 1), &paid),
            Err(Ok(InvoiceError::AmountMismatch))
        );
    }
    s.client.mark_paid(&i, &tx(&s.env, 1), &TEN_USDC);
}

#[test]
fn unknown_invoice_cannot_be_paid() {
    let s = setup();
    assert_eq!(
        s.client
            .try_mark_paid(&id(&s.env, 9), &tx(&s.env, 1), &TEN_USDC),
        Err(Ok(InvoiceError::InvoiceNotFound))
    );
}

#[test]
fn payment_accepted_up_to_and_including_end_of_grace_window() {
    let s = setup();
    let expires = NOW + 3_600;

    let a = s.create(1);
    s.env.ledger().set_timestamp(expires);
    s.client.mark_paid(&a, &tx(&s.env, 1), &TEN_USDC);

    s.env.ledger().set_timestamp(NOW);
    let b = s.create(2);
    s.env.ledger().set_timestamp(expires + GRACE);
    s.client.mark_paid(&b, &tx(&s.env, 2), &TEN_USDC);
}

#[test]
fn payment_rejected_one_second_after_grace_window() {
    let s = setup();
    let i = s.create(1);
    s.env.ledger().set_timestamp(NOW + 3_600 + GRACE + 1);
    assert_eq!(
        s.client.try_mark_paid(&i, &tx(&s.env, 1), &TEN_USDC),
        Err(Ok(InvoiceError::InvoiceExpired))
    );
}

#[test]
fn expiry_near_u64_max_reports_overflow_not_wraparound() {
    let s = setup();
    let i = id(&s.env, 1);
    s.client
        .create_invoice(&i, &s.merchant, &TEN_USDC, &(u64::MAX - 1));
    // expires_at + GRACE overflows u64. Without a checked add this would wrap to a
    // small number and the invoice would look long expired.
    assert_eq!(
        s.client.try_mark_paid(&i, &tx(&s.env, 1), &TEN_USDC),
        Err(Ok(InvoiceError::ExpiryOverflow))
    );
}

// -------------------------------------------------------------- cancellation

#[test]
fn cancel_only_from_pending() {
    let s = setup();
    let i = s.create(1);
    s.client.cancel_invoice(&i);
    assert_eq!(s.client.get_invoice_status(&i), InvoiceStatus::Cancelled);
    assert_eq!(
        s.client.try_cancel_invoice(&i),
        Err(Ok(InvoiceError::NotPending))
    );
    assert_eq!(
        s.client.try_mark_paid(&i, &tx(&s.env, 1), &TEN_USDC),
        Err(Ok(InvoiceError::NotPending))
    );

    let paid = s.create(2);
    s.client.mark_paid(&paid, &tx(&s.env, 2), &TEN_USDC);
    assert_eq!(
        s.client.try_cancel_invoice(&paid),
        Err(Ok(InvoiceError::NotPending))
    );
}

// ------------------------------------------------------------------- expiry

#[test]
fn batch_expire_only_expires_pending_invoices_past_grace() {
    let s = setup();
    let pending_old = s.create(1);
    let paid = s.create(2);
    let cancelled = s.create(3);
    s.client.mark_paid(&paid, &tx(&s.env, 2), &TEN_USDC);
    s.client.cancel_invoice(&cancelled);

    s.env.ledger().set_timestamp(NOW + 3_000);
    let fresh = id(&s.env, 4);
    s.client
        .create_invoice(&fresh, &s.merchant, &TEN_USDC, &(NOW + 10_000));

    s.env.ledger().set_timestamp(NOW + 3_600 + GRACE + 1);
    let unknown = id(&s.env, 9);
    let n = s.client.batch_expire(&vec![
        &s.env,
        pending_old.clone(),
        paid.clone(),
        cancelled.clone(),
        fresh.clone(),
        unknown,
    ]);
    assert_eq!(n, 1);
    assert_eq!(
        s.client.get_invoice_status(&pending_old),
        InvoiceStatus::Expired
    );
    assert_eq!(s.client.get_invoice_status(&paid), InvoiceStatus::Paid);
    assert_eq!(
        s.client.get_invoice_status(&cancelled),
        InvoiceStatus::Cancelled
    );
    assert_eq!(s.client.get_invoice_status(&fresh), InvoiceStatus::Pending);
}

#[test]
fn batch_expire_leaves_invoices_inside_grace_window() {
    let s = setup();
    let i = s.create(1);
    s.env.ledger().set_timestamp(NOW + 3_600 + GRACE);
    assert_eq!(s.client.batch_expire(&vec![&s.env, i.clone()]), 0);
    assert_eq!(s.client.get_invoice_status(&i), InvoiceStatus::Pending);
}

#[test]
fn expired_invoice_cannot_be_paid_or_expired_again() {
    let s = setup();
    let i = s.create(1);
    s.env.ledger().set_timestamp(NOW + 3_600 + GRACE + 1);
    assert_eq!(s.client.batch_expire(&vec![&s.env, i.clone()]), 1);
    assert_eq!(s.client.batch_expire(&vec![&s.env, i.clone()]), 0);
    assert_eq!(
        s.client.try_mark_paid(&i, &tx(&s.env, 1), &TEN_USDC),
        Err(Ok(InvoiceError::NotPending))
    );
}

#[test]
fn batch_expire_needs_no_auth() {
    let env = Env::default();
    env.ledger().set_timestamp(NOW);
    let admin = Address::generate(&env);
    let contract = env.register(InvoiceContract, (&admin, GRACE));
    let client = InvoiceContractClient::new(&env, &contract);
    let i = id(&env, 1);
    env.mock_all_auths();
    client.create_invoice(&i, &Address::generate(&env), &TEN_USDC, &(NOW + 10));
    env.set_auths(&[]);
    env.ledger().set_timestamp(NOW + 10 + GRACE + 1);
    assert_eq!(client.batch_expire(&vec![&env, i.clone()]), 1);
}

#[test]
fn batch_expire_rejects_oversized_batches() {
    let s = setup();
    let mut ids = Vec::new(&s.env);
    for n in 0..=MAX_BATCH_EXPIRE {
        ids.push_back(id(&s.env, n as u8));
    }
    assert_eq!(
        s.client.try_batch_expire(&ids),
        Err(Ok(InvoiceError::BatchTooLarge))
    );
}

// -------------------------------------------------------------- grace window

#[test]
fn grace_window_set_and_capped() {
    let s = setup();
    assert_eq!(s.client.get_grace_window(), GRACE);
    s.client.set_grace_window(&MAX_GRACE_WINDOW_SECS);
    assert_eq!(s.client.get_grace_window(), MAX_GRACE_WINDOW_SECS);
    assert_eq!(
        s.client.try_set_grace_window(&(MAX_GRACE_WINDOW_SECS + 1)),
        Err(Ok(InvoiceError::GraceWindowTooLong))
    );
    s.client.set_grace_window(&0);
    assert_eq!(s.client.get_grace_window(), 0);
}

#[test]
#[should_panic(expected = "grace window too long")]
fn constructor_rejects_oversized_grace_window() {
    let env = Env::default();
    let admin = Address::generate(&env);
    env.register(InvoiceContract, (&admin, MAX_GRACE_WINDOW_SECS + 1));
}

// ------------------------------------------------------------------- pausing

#[test]
fn every_mutation_rejected_while_paused() {
    let s = setup();
    let i = s.create(1);
    s.client.pause();
    let paused = Err(Ok(InvoiceError::Paused));
    assert_eq!(
        s.client
            .try_create_invoice(&id(&s.env, 2), &s.merchant, &TEN_USDC, &(NOW + 10)),
        paused
    );
    assert_eq!(
        s.client.try_mark_paid(&i, &tx(&s.env, 1), &TEN_USDC),
        paused
    );
    assert_eq!(s.client.try_cancel_invoice(&i), paused);
    assert_eq!(
        s.client.try_batch_expire(&vec![&s.env, i.clone()]),
        Err(Ok(InvoiceError::Paused))
    );
    assert_eq!(s.client.try_set_grace_window(&0), paused);
    assert_eq!(
        s.client.try_transfer_admin(&Address::generate(&s.env)),
        paused
    );
    // Reads still work.
    assert_eq!(s.client.get_invoice_status(&i), InvoiceStatus::Pending);

    assert_eq!(s.client.try_pause(), Err(Ok(InvoiceError::AlreadyPaused)));
    s.client.unpause();
    assert_eq!(s.client.try_unpause(), Err(Ok(InvoiceError::NotPaused)));
    s.client.mark_paid(&i, &tx(&s.env, 1), &TEN_USDC);
}

// --------------------------------------------------------------------- admin

#[test]
fn two_step_admin_transfer_works_while_paused() {
    let s = setup();
    let next = Address::generate(&s.env);
    assert_eq!(
        s.client.try_accept_admin(),
        Err(Ok(InvoiceError::NoPendingAdmin))
    );
    s.client.transfer_admin(&next);
    assert_eq!(s.client.admin(), s.admin);
    s.client.pause();
    s.client.accept_admin();
    let auths = s.env.auths();
    assert_eq!(auths[0].0, next);
    assert_eq!(s.client.admin(), next);
    assert_eq!(s.client.pending_admin(), None);
}

// -------------------------------------------------------------------- events

#[test]
fn each_state_change_emits_one_event() {
    let s = setup();
    let i = s.create(1);
    assert_eq!(s.env.events().all().events().len(), 1);
    s.client.mark_paid(&i, &tx(&s.env, 1), &TEN_USDC);
    assert_eq!(s.env.events().all().events().len(), 1);
}

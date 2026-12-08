extern crate std;

use super::*;
use soroban_sdk::testutils::{Address as _, Events as _, Ledger as _};
use soroban_sdk::Env;

struct Setup {
    env: Env,
    admin: Address,
    client: ComplianceContractClient<'static>,
}

fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_000);
    let admin = Address::generate(&env);
    let id = env.register(ComplianceContract, (&admin,));
    let client = ComplianceContractClient::new(&env, &id);
    Setup { env, admin, client }
}

#[test]
fn unknown_address_is_not_allowed() {
    let s = setup();
    let who = Address::generate(&s.env);
    assert!(!s.client.is_allowed(&who));
    assert_eq!(s.client.status(&who), AddressStatus::Unknown);
}

#[test]
fn allow_then_is_allowed() {
    let s = setup();
    let who = Address::generate(&s.env);
    s.client.allow_address(&who);
    assert!(s.client.is_allowed(&who));
    assert_eq!(s.client.status(&who), AddressStatus::Allowed);
}

#[test]
fn block_takes_precedence_over_allow() {
    let s = setup();
    let who = Address::generate(&s.env);
    s.client.allow_address(&who);
    s.client.block_address(&who);
    assert!(!s.client.is_allowed(&who));
    // Allowing again does not lift the block.
    s.client.allow_address(&who);
    assert!(!s.client.is_allowed(&who));
    assert_eq!(s.client.status(&who), AddressStatus::Blocked);
}

#[test]
fn block_takes_precedence_over_time_bounded_allow() {
    let s = setup();
    let who = Address::generate(&s.env);
    s.client.allow_address_until(&who, &5_000);
    s.client.block_address(&who);
    assert!(!s.client.is_allowed(&who));
}

#[test]
fn clear_removes_block_and_allow() {
    let s = setup();
    let who = Address::generate(&s.env);
    s.client.allow_address(&who);
    s.client.block_address(&who);
    s.client.clear_address(&who);
    assert!(!s.client.is_allowed(&who));
    assert_eq!(s.client.status(&who), AddressStatus::Unknown);
}

#[test]
fn time_bounded_allow_expires_exactly_at_boundary() {
    let s = setup();
    let who = Address::generate(&s.env);
    s.client.allow_address_until(&who, &2_000);
    s.env.ledger().set_timestamp(1_999);
    assert!(s.client.is_allowed(&who));
    s.env.ledger().set_timestamp(2_000);
    assert!(!s.client.is_allowed(&who));
    s.env.ledger().set_timestamp(2_001);
    assert!(!s.client.is_allowed(&who));
}

#[test]
fn time_bounded_allow_rejects_past_or_now() {
    let s = setup();
    let who = Address::generate(&s.env);
    assert_eq!(
        s.client.try_allow_address_until(&who, &1_000),
        Err(Ok(ComplianceError::ExpiryNotInFuture))
    );
    assert_eq!(
        s.client.try_allow_address_until(&who, &999),
        Err(Ok(ComplianceError::ExpiryNotInFuture))
    );
}

#[test]
fn permanent_and_time_bounded_allows_replace_each_other() {
    let s = setup();
    let who = Address::generate(&s.env);
    s.client.allow_address_until(&who, &2_000);
    s.client.allow_address(&who);
    s.env.ledger().set_timestamp(3_000);
    assert!(s.client.is_allowed(&who));

    s.client.allow_address_until(&who, &4_000);
    assert_eq!(s.client.status(&who), AddressStatus::AllowedUntil(4_000));
    s.env.ledger().set_timestamp(4_000);
    assert!(!s.client.is_allowed(&who));
}

#[test]
fn every_mutation_is_rejected_while_paused() {
    let s = setup();
    let who = Address::generate(&s.env);
    s.client.allow_address(&who);
    s.client.pause();
    assert!(s.client.is_paused());

    let paused = Err(Ok(ComplianceError::Paused));
    assert_eq!(s.client.try_allow_address(&who), paused);
    assert_eq!(s.client.try_allow_address_until(&who, &9_000), paused);
    assert_eq!(s.client.try_block_address(&who), paused);
    assert_eq!(s.client.try_clear_address(&who), paused);
    let other = Address::generate(&s.env);
    assert_eq!(s.client.try_transfer_admin(&other), paused);

    // Reads still work while paused.
    assert!(s.client.is_allowed(&who));

    s.client.unpause();
    s.client.block_address(&who);
    assert!(!s.client.is_allowed(&who));
}

#[test]
fn pause_and_unpause_reject_redundant_calls() {
    let s = setup();
    assert_eq!(s.client.try_unpause(), Err(Ok(ComplianceError::NotPaused)));
    s.client.pause();
    assert_eq!(
        s.client.try_pause(),
        Err(Ok(ComplianceError::AlreadyPaused))
    );
}

#[test]
fn mutations_require_admin_auth() {
    let env = Env::default();
    let admin = Address::generate(&env);
    let id = env.register(ComplianceContract, (&admin,));
    let client = ComplianceContractClient::new(&env, &id);
    let who = Address::generate(&env);
    // No auths mocked: every admin call must fail.
    assert!(client.try_allow_address(&who).is_err());
    assert!(client.try_block_address(&who).is_err());
    assert!(client.try_clear_address(&who).is_err());
    assert!(client.try_pause().is_err());
    assert!(client.try_transfer_admin(&who).is_err());
}

#[test]
fn allow_records_admin_as_the_authorizer() {
    let s = setup();
    let who = Address::generate(&s.env);
    s.client.allow_address(&who);
    let auths = s.env.auths();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0].0, s.admin);
}

#[test]
fn two_step_admin_transfer() {
    let s = setup();
    let next = Address::generate(&s.env);
    assert_eq!(
        s.client.try_accept_admin(),
        Err(Ok(ComplianceError::NoPendingAdmin))
    );
    s.client.transfer_admin(&next);
    // Proposal alone changes nothing.
    assert_eq!(s.client.admin(), s.admin);
    assert_eq!(s.client.pending_admin(), Some(next.clone()));

    s.client.accept_admin();
    // auths() reflects the most recent invocation, so read it before any getter.
    let auths = s.env.auths();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0].0, next);
    assert_eq!(s.client.admin(), next);
    assert_eq!(s.client.pending_admin(), None);
}

#[test]
fn accept_admin_works_while_paused() {
    let s = setup();
    let next = Address::generate(&s.env);
    s.client.transfer_admin(&next);
    s.client.pause();
    s.client.accept_admin();
    assert_eq!(s.client.admin(), next);
}

#[test]
fn state_changes_emit_events() {
    let s = setup();
    let who = Address::generate(&s.env);
    s.client.block_address(&who);
    assert_eq!(s.env.events().all().events().len(), 1);
}

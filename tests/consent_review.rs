//! Regression tests for the findings of the independent review of the consent module.
#![cfg(feature = "consent")]
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use ufo_types::consent::*;

fn day(month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2025, month, day).unwrap()
}
fn at(month: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2025, month, d, 12, 0, 0).unwrap()
}
fn v(major: u64, minor: u64, patch: u64) -> Version {
    Version {
        major,
        minor,
        patch,
    }
}
fn pv(version: Version, published: NaiveDate, improving: bool) -> PolicyVersion {
    PolicyVersion {
        version,
        reviewed: true,
        published,
        privacy_improving: improving,
        meaning: format!("m{}.{}", version.major, version.minor),
        change_log: "change".into(),
    }
}
fn policy(versions: Vec<PolicyVersion>) -> Policy {
    Policy {
        scope: PolicyScope::GroupAllowed,
        id: "p".into(),
        kind: "privacy".into(),
        versions,
        regions: vec![],
    }
}
fn approve(person: &str, version: Version, when: DateTime<Utc>) -> ConsentRecord {
    ConsentRecord {
        person: person.into(),
        subject: None,
        actor: ActorKind::Adult,
        policy: "p".into(),
        version,
        timestamp: when,
        scope: ConsentScope::Individual,
    }
}
fn family(person: &str, version: Version, when: DateTime<Utc>) -> ConsentRecord {
    ConsentRecord {
        scope: ConsentScope::Group { group: "g".into() },
        ..approve(person, version, when)
    }
}
fn opt_out(person: &str, version: Version, when: DateTime<Utc>) -> OptOutRecord {
    OptOutRecord {
        person: person.into(),
        subject: None,
        actor: ActorKind::Adult,
        policy: "p".into(),
        version,
        timestamp: when,
        scope: ConsentScope::Individual,
    }
}
fn family_opt_out(person: &str, version: Version, when: DateTime<Utc>) -> OptOutRecord {
    OptOutRecord {
        scope: ConsentScope::Group { group: "g".into() },
        ..opt_out(person, version, when)
    }
}
/// 1.0 from 1 January, a worsening 1.1 announced 1 June (effective 30 August).
fn two_lines() -> Policy {
    policy(vec![
        pv(v(1, 0, 0), day(1, 1), false),
        pv(v(1, 1, 0), day(6, 1), false),
    ])
}

#[test]
fn a_first_release_can_be_consented_to_on_publication() {
    let p = policy(vec![pv(v(1, 0, 0), day(1, 1), false)]);
    let r = [approve("a", v(1, 0, 0), at(1, 1))];
    assert!(p.covers_at(&v(1, 0, 0), "a", None, at(1, 1), &r, &[]));
}

#[test]
fn approving_a_pending_version_covers_a_new_signup_during_grace() {
    let p = two_lines();
    let r = [approve("a", v(1, 1, 0), at(6, 5))];
    for target in [v(1, 0, 0), v(1, 1, 0)] {
        assert!(p.covers_at(&target, "a", None, at(6, 6), &r, &[]));
        assert!(p.covers_at(&v(1, 1, 0), "a", None, at(9, 15), &r, &[]));
    }
}

#[test]
fn a_privacy_improvement_keeps_earlier_approvals() {
    let p = policy(vec![
        pv(v(1, 0, 0), day(1, 1), false),
        pv(v(1, 1, 0), day(2, 1), true),
    ]);
    let r = [approve("a", v(1, 0, 0), at(1, 2))];
    assert!(p.covers_at(&v(1, 1, 0), "a", None, at(2, 2), &r, &[]));
}

#[test]
fn neither_a_patch_nor_a_later_improvement_skips_a_pending_grace_period() {
    let mut p = two_lines();
    p.versions.push(pv(v(1, 1, 1), day(6, 2), true));
    let r = [approve("a", v(1, 0, 0), at(1, 2))];
    assert_eq!(p.effective_from(&v(1, 1, 1)), Some(day(8, 30)));
    assert!(p.covers_at(&v(1, 0, 0), "a", None, at(6, 3), &r, &[]));
    p.versions.push(pv(v(1, 2, 0), day(6, 3), true));
    p.validate().unwrap();
    assert_eq!(p.effective_from(&v(1, 2, 0)), Some(day(8, 30)));
    assert!(p.covers_at(&v(1, 0, 0), "a", None, at(6, 4), &r, &[]));
    assert!(!p.covers_at(&v(1, 2, 0), "a", None, at(8, 31), &r, &[]));
}

#[test]
fn a_typo_patch_keeps_callers_pinned_to_the_earlier_patch() {
    let p = policy(vec![
        pv(v(1, 0, 0), day(1, 1), false),
        pv(v(1, 0, 1), day(2, 1), false),
    ]);
    let r = [approve("a", v(1, 0, 0), at(1, 2))];
    assert!(p.covers_at(&v(1, 0, 0), "a", None, at(12, 1), &r, &[]));
}

#[test]
fn the_current_line_can_be_patched_while_the_next_is_pending() {
    let mut p = two_lines();
    p.versions.push(pv(v(1, 0, 1), day(6, 2), false));
    p.validate().unwrap();
    p.versions.push(pv(v(1, 0, 1), day(6, 3), false));
    assert!(p.validate().is_err());
}

#[test]
fn a_later_explicit_approval_restores_coverage_after_an_opt_out() {
    let p = policy(vec![
        pv(v(1, 0, 0), day(1, 1), false),
        pv(v(1, 0, 1), day(4, 1), false),
    ]);
    let out = [opt_out("a", v(1, 0, 0), at(2, 1))];
    let mut r = vec![approve("a", v(1, 0, 0), at(1, 2))];
    assert!(!p.covers_at(&v(1, 0, 0), "a", None, at(2, 2), &r, &out));
    assert!(!p.covers_at(&v(1, 0, 1), "a", None, at(5, 1), &r, &out));
    r.push(approve("a", v(1, 0, 0), at(2, 1))); // a tie goes to the opt-out
    assert!(!p.covers_at(&v(1, 0, 0), "a", None, at(3, 2), &r, &out));
    r.push(approve("a", v(1, 0, 0), at(3, 1)));
    assert!(p.covers_at(&v(1, 0, 0), "a", None, at(3, 2), &r, &out));
    assert!(p.covers_at(&v(1, 0, 1), "a", None, at(5, 1), &r, &out));
}

#[test]
fn an_opt_out_of_a_pending_change_leaves_the_current_terms_until_it_applies() {
    let p = two_lines();
    let out = [opt_out("a", v(1, 1, 0), at(6, 2))];
    let mut r = vec![approve("a", v(1, 0, 0), at(1, 2))];
    assert!(p.covers_at(&v(1, 0, 0), "a", None, at(6, 3), &r, &out));
    assert!(!p.covers_at(&v(1, 1, 0), "a", None, at(6, 3), &r, &out));
    r.push(approve("a", v(1, 1, 0), at(6, 5)));
    assert!(p.covers_at(&v(1, 1, 0), "a", None, at(9, 15), &r, &out));
}

#[test]
fn a_group_opt_out_never_voids_another_adults_own_approval() {
    let p = policy(vec![pv(v(1, 0, 0), day(1, 1), false)]);
    let out = [family_opt_out("b", v(1, 0, 0), at(2, 1))];
    let own = [approve("a", v(1, 0, 0), at(1, 2))];
    let shared = [family("a", v(1, 0, 0), at(1, 2))];
    assert!(p.covers_at(&v(1, 0, 0), "a", Some("g"), at(2, 2), &own, &out));
    assert!(!p.covers_at(&v(1, 0, 0), "a", Some("g"), at(2, 2), &shared, &out));
    // only the objector lifts it
    let again = [family("a", v(1, 0, 0), at(3, 1))];
    assert!(!p.covers_at(&v(1, 0, 0), "kid", Some("g"), at(3, 2), &again, &out));
    let lifted = [family("b", v(1, 0, 0), at(3, 1))];
    assert!(p.covers_at(&v(1, 0, 0), "kid", Some("g"), at(3, 2), &lifted, &out));
}

#[test]
fn an_individual_opt_out_stays_about_its_own_subject() {
    let p = policy(vec![pv(v(1, 0, 0), day(1, 1), false)]);
    let shared = [family("a", v(1, 0, 0), at(1, 2))];
    let out = [opt_out("a", v(1, 0, 0), at(2, 1))];
    assert!(!p.covers_at(&v(1, 0, 0), "a", Some("g"), at(2, 2), &shared, &out));
    assert!(p.covers_at(&v(1, 0, 0), "kid", Some("g"), at(2, 2), &shared, &out));
}

#[test]
fn children_and_devices_cannot_opt_anyone_out() {
    let p = policy(vec![pv(v(1, 0, 0), day(1, 1), false)]);
    let shared = [family("a", v(1, 0, 0), at(1, 2))];
    for actor in [ActorKind::Child, ActorKind::Device] {
        let mut out = family_opt_out("kid", v(1, 0, 0), at(2, 1));
        out.actor = actor;
        assert!(out.validate().is_err());
        assert!(p.covers_at(&v(1, 0, 0), "kid", Some("g"), at(2, 2), &shared, &[out]));
    }
}

#[test]
fn an_adult_can_consent_about_a_named_subject() {
    let mut p = policy(vec![pv(v(1, 0, 0), day(1, 1), false)]);
    p.scope = PolicyScope::IndividualOnly;
    let mut about_kid = approve("a", v(1, 0, 0), at(1, 2));
    about_kid.subject = Some("kid".into());
    let r = [about_kid];
    assert!(p.covers_at(&v(1, 0, 0), "kid", None, at(1, 3), &r, &[]));
    assert!(!p.covers_at(&v(1, 0, 0), "a", None, at(1, 3), &r, &[]));
    let mut out = opt_out("a", v(1, 0, 0), at(2, 1));
    out.subject = Some("kid".into());
    assert!(!p.covers_at(&v(1, 0, 0), "kid", None, at(2, 2), &r, &[out]));
}

#[test]
fn a_record_from_a_timezone_ahead_of_utc_counts_on_publication_day() {
    let p = policy(vec![pv(v(1, 0, 0), day(1, 1), false)]);
    // 09:00 on 1 January in Sydney is 22:00 UTC on 31 December.
    let morning = Utc.with_ymd_and_hms(2024, 12, 31, 22, 0, 0).unwrap();
    let r = approve("a", v(1, 0, 0), morning);
    p.validate_record(&r).unwrap();
    assert!(p.covers_at(&v(1, 0, 0), "a", None, morning, &[r], &[]));
}

#[test]
fn a_future_dated_record_cannot_block_the_history() {
    let mut history = ConsentHistory::default();
    let far = approve(
        "a",
        v(1, 0, 0),
        Utc.with_ymd_and_hms(2099, 1, 1, 0, 0, 0).unwrap(),
    );
    assert_eq!(
        history.append(far, at(1, 2)),
        Err(ConsentError::FutureDated)
    );
    history
        .append(approve("a", v(1, 0, 0), at(1, 2)), at(1, 2))
        .unwrap();
}

#[test]
fn clif_export_refuses_what_it_cannot_render_and_carries_opt_outs() {
    let mut p = policy(vec![pv(v(1, 0, 0), day(1, 1), false)]);
    let out = [opt_out("a", v(1, 0, 0), at(2, 1))];
    let text = export_clif(&p, &[], &out).unwrap().to_string();
    assert!(text.contains("\"opt-out\""));
    assert!(text.contains("\"policy-effective\""));
    p.versions[0].change_log = "page\u{c}break".into();
    assert_eq!(export_clif(&p, &[], &[]), Err(ConsentError::Unrenderable));
}

#[test]
fn regions_are_named_once() {
    let mut p = policy(vec![pv(v(1, 0, 0), day(1, 1), false)]);
    let region = |name: &str| RegionConsent {
        region: name.into(),
        level: ConsentLevel::OptIn,
        notice: None,
    };
    p.regions = vec![region("")];
    assert!(p.validate().is_err());
    p.regions = vec![region("R"), region("R")];
    assert!(p.validate().is_err());
}

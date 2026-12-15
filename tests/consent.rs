#![cfg(feature = "consent")]
use chrono::{NaiveDate, TimeZone, Utc};
use ufo_types::clif::{Sentence, Term};
use ufo_types::consent::*;

fn version(patch: u64) -> PolicyVersion {
    PolicyVersion {
        version: Version {
            major: 1,
            minor: 0,
            patch,
        },
        reviewed: true,
        published: NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
        privacy_improving: false,
        meaning: "meaning-1".into(),
        change_log: "correction".into(),
    }
}
fn policy() -> Policy {
    Policy {
        scope: PolicyScope::GroupAllowed,
        id: "notice".into(),
        kind: "privacy".into(),
        versions: vec![version(0), version(1)],
        regions: vec![RegionConsent {
            region: "R".into(),
            level: ConsentLevel::OptIn,
            notice: None,
        }],
    }
}
fn record() -> ConsentRecord {
    ConsentRecord {
        person: "adult".into(),
        actor: ActorKind::Adult,
        policy: "notice".into(),
        version: Version {
            major: 1,
            minor: 0,
            patch: 0,
        },
        timestamp: Utc.with_ymd_and_hms(2025, 1, 2, 0, 0, 0).unwrap(),
        scope: ConsentScope::Group { group: "g".into() },
    }
}
#[test]
fn round_trip_and_strict_decode() {
    let p = policy();
    p.validate().unwrap();
    assert_eq!(
        serde_json::from_str::<Policy>(&serde_json::to_string(&p).unwrap()).unwrap(),
        p
    );
    assert!(
        serde_json::from_str::<Policy>(
            &serde_json::to_string(&p)
                .unwrap()
                .replace("\"kind\":", "\"extra\":1,\"kind\":")
        )
        .is_err()
    );
    assert!(serde_json::from_str::<ConsentLevel>("\"invented\"").is_err());
    let c = ConsentLevel::Other("custom".into());
    assert_eq!(
        serde_json::from_str::<ConsentLevel>(&serde_json::to_string(&c).unwrap()).unwrap(),
        c
    );
}
#[test]
fn review_patch_and_notice() {
    let mut p = policy();
    p.versions[1].meaning = "different".into();
    assert!(p.validate().is_err());
    p.versions[1].meaning = "meaning-1".into();
    p.versions[1].reviewed = false;
    assert!(p.validate().is_err());
    assert_eq!(
        version(0).effective_date().unwrap(),
        NaiveDate::from_ymd_opt(2025, 4, 1).unwrap()
    );
    let mut v = version(0);
    v.privacy_improving = true;
    assert_eq!(v.effective_date().unwrap(), v.published);
}
#[test]
fn coverage_requires_adult_and_scope_and_compatible_version() {
    let r = record();
    let v = version(1).version;
    assert!(r.covers("notice", &v, "adult", None, ActorKind::Adult));
    assert!(r.covers("notice", &v, "other", Some("g"), ActorKind::Adult));
    assert!(!r.covers("notice", &v, "", Some("g"), ActorKind::Adult));
    assert!(!r.covers("notice", &v, "other", Some("g"), ActorKind::Child));
    assert!(!r.covers("notice", &v, "other", Some("g"), ActorKind::Device));
    assert!(!r.covers(
        "notice",
        &Version {
            major: 1,
            minor: 1,
            patch: 0
        },
        "adult",
        None,
        ActorKind::Adult
    ));
    let mut individual = r;
    individual.scope = ConsentScope::Individual;
    assert!(!individual.covers("notice", &v, "other", Some("g"), ActorKind::Adult));
}
#[test]
fn clif_escape_and_export() {
    let s = Sentence::Atom {
        predicate: "p x".into(),
        arguments: vec![Term::String("a'\\b\n".into())],
    };
    assert_eq!(s.to_string(), "(\"p x\" 'a\\'\\\\b\n')");
    let text = export_clif(&policy(), &[record()]).unwrap().to_string();
    assert!(text.contains("consent-record"));
    assert!(text.contains("forall"));
    assert!(text.contains("approval-matches"));
    assert!(!text.contains("\"covers\""));
}

#[test]
fn append_only_history_rejects_ineligible_and_backdated_records() {
    let mut history = ConsentHistory::default();
    let r = record();
    history.append(r.clone()).unwrap();
    let mut old = r.clone();
    old.timestamp -= chrono::Duration::seconds(1);
    assert!(history.append(old).is_err());
    let mut child = r;
    child.actor = ActorKind::Child;
    assert!(history.append(child).is_err());
    let json = serde_json::to_string(&history).unwrap();
    assert_eq!(
        serde_json::from_str::<ConsentHistory>(&json).unwrap(),
        history
    );
    assert!(
        serde_json::from_str::<ConsentHistory>(
            &json.replace("adult\",\"policy", "child\",\"policy")
        )
        .is_err()
    );
}
#[test]
fn clif_data_roundtrip_and_invalid_character() {
    let text = export_clif(&policy(), &[record()]).unwrap();
    assert_eq!(
        serde_json::from_str::<ufo_types::clif::Text>(&serde_json::to_string(&text).unwrap())
            .unwrap(),
        text
    );
    let invalid = ufo_types::clif::Text {
        sentences: vec![Sentence::Atom {
            predicate: "bad\\name".into(),
            arguments: vec![],
        }],
    };
    assert!(invalid.render().is_err());
}

#[test]
fn individual_only_and_opt_out_window() {
    let mut p = policy();
    p.scope = PolicyScope::IndividualOnly;
    assert!(p.validate_record(&record()).is_err());
    let mut r = record();
    r.scope = ConsentScope::Individual;
    p.validate_record(&r).unwrap();
    let v = version(0);
    assert!(v.may_opt_out_on(v.published));
    assert!(!v.may_opt_out_on(v.effective_date().unwrap()));
    let mut v = v;
    v.privacy_improving = true;
    assert!(!v.may_opt_out_on(v.published));
}

#[test]
fn historical_coverage_respects_effective_dates_and_opt_outs() {
    let mut p = policy();
    p.versions.truncate(1);
    p.versions[0].privacy_improving = true;
    let mut next = version(0);
    next.version.minor = 1;
    next.meaning = "new meaning".into();
    next.published = NaiveDate::from_ymd_opt(2025, 2, 1).unwrap();
    p.versions.push(next.clone());
    let r = record();
    let at = |month, day| Utc.with_ymd_and_hms(2025, month, day, 0, 0, 0).unwrap();
    let query = |time, opt_outs: &[OptOutRecord]| {
        p.covers_at(
            &next.version,
            "other",
            Some("g"),
            ActorKind::Adult,
            time,
            std::slice::from_ref(&r),
            opt_outs,
        )
    };
    assert!(!query(at(1, 31), &[])); // target is not published
    assert!(query(at(2, 1), &[])); // prior approval during grace
    assert!(query(at(5, 1) - chrono::Duration::seconds(1), &[]));
    assert!(!query(at(5, 2), &[])); // new version effective, no approval
    let withdrawal = OptOutRecord {
        person: "other".into(),
        policy: "notice".into(),
        version: next.version,
        timestamp: at(3, 1),
        scope: ConsentScope::Individual,
    };
    assert!(query(at(2, 28), std::slice::from_ref(&withdrawal)));
    assert!(!query(at(3, 1), std::slice::from_ref(&withdrawal)));
    let family_withdrawal = OptOutRecord {
        person: "another-adult".into(),
        scope: ConsentScope::Group { group: "g".into() },
        ..withdrawal
    };
    assert!(!query(at(3, 1), &[family_withdrawal]));
    let mut future = r.clone();
    future.timestamp = at(3, 2);
    assert!(!p.covers_at(
        &next.version,
        "other",
        Some("g"),
        ActorKind::Adult,
        at(3, 1),
        &[future],
        &[]
    ));
    p.versions[1].privacy_improving = true;
    assert!(!p.covers_at(
        &next.version,
        "other",
        Some("g"),
        ActorKind::Adult,
        at(2, 1),
        &[r],
        &[]
    ));
}

#[test]
fn coverage_rejects_stale_and_withdrawn_approvals_without_rewriting_history() {
    let mut p = policy();
    p.versions.truncate(1);
    p.versions[0].privacy_improving = true;
    let mut next = version(0);
    next.version.minor = 1;
    next.meaning = "new".into();
    next.published = NaiveDate::from_ymd_opt(2025, 2, 1).unwrap();
    p.versions.push(next.clone());
    let instant = |month, day| Utc.with_ymd_and_hms(2025, month, day, 0, 0, 0).unwrap();
    let old = record();
    let mut new = old.clone();
    new.version = next.version;
    new.timestamp = instant(2, 1);
    let withdrawal = OptOutRecord {
        person: "adult".into(),
        policy: "notice".into(),
        version: next.version,
        timestamp: instant(3, 1),
        scope: ConsentScope::Individual,
    };
    let covers = |target, time, records: &[ConsentRecord], outs: &[OptOutRecord]| {
        p.covers_at(
            target,
            "other",
            Some("g"),
            ActorKind::Adult,
            time,
            records,
            outs,
        )
    };
    assert!(covers(
        &next.version,
        instant(2, 28),
        std::slice::from_ref(&old),
        std::slice::from_ref(&withdrawal)
    ));
    assert!(!covers(
        &next.version,
        instant(3, 1),
        std::slice::from_ref(&old),
        std::slice::from_ref(&withdrawal)
    ));
    assert!(!covers(
        &next.version,
        instant(5, 2),
        std::slice::from_ref(&new),
        std::slice::from_ref(&withdrawal)
    ));
    assert!(covers(
        &next.version,
        instant(5, 2),
        std::slice::from_ref(&new),
        &[]
    ));
    assert!(!covers(
        &old.version,
        instant(5, 2),
        std::slice::from_ref(&old),
        &[]
    ));
}

//! Serializable policy and consent evidence. Storage, identity verification,
//! group membership, and enforcement remain the caller's responsibility.
use crate::clif::{Sentence, Term, Text};
use chrono::{DateTime, Days, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}
impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyVersion {
    pub version: Version,
    /// Attestation supplied by the publisher, not proof of a review.
    pub reviewed: bool,
    pub published: NaiveDate,
    pub privacy_improving: bool,
    /// Publisher-supplied identity of the policy's meaning.
    pub meaning: String,
    pub change_log: String,
}
impl PolicyVersion {
    /// Publication is notice; the grace period is 90 calendar days.
    /// Whether the publication grace period contains this date.
    pub fn may_opt_out_on(&self, date: NaiveDate) -> bool {
        self.effective_date()
            .is_some_and(|end| self.published <= date && date < end)
    }
    pub fn effective_date(&self) -> Option<NaiveDate> {
        self.published
            .checked_add_days(Days::new(if self.privacy_improving { 0 } else { 90 }))
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentLevel {
    GuardianRequired,
    OptIn,
    Other(String),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegionConsent {
    pub region: String,
    pub level: ConsentLevel,
    pub notice: Option<String>,
}
/// Whether group approvals are permitted for this policy's consent purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyScope {
    IndividualOnly,
    GroupAllowed,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub scope: PolicyScope,
    pub id: String,
    pub kind: String,
    pub versions: Vec<PolicyVersion>,
    pub regions: Vec<RegionConsent>,
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConsentError {
    #[error("invalid policy: {0}")]
    Policy(&'static str),
    #[error("only an adult person can approve")]
    IneligibleActor,
    #[error("history must be appended in timestamp order")]
    OutOfOrder,
    #[error("group approval is not permitted for this policy")]
    GroupNotAllowed,
    #[error("record references an unknown policy or version")]
    UnknownVersion,
}
impl Policy {
    /// Evaluate a published version at a specific UTC instant using supplied evidence.
    /// During its grace period, the most recent effective version supplies the approval.
    #[allow(clippy::too_many_arguments)]
    pub fn covers_at(
        &self,
        version: &Version,
        person: &str,
        group: Option<&str>,
        actor: ActorKind,
        at: DateTime<Utc>,
        records: &[ConsentRecord],
        opt_outs: &[OptOutRecord],
    ) -> bool {
        if self.validate().is_err() || person.is_empty() || actor != ActorKind::Adult {
            return false;
        }
        let date = at.date_naive();
        let Some(target_index) = self
            .versions
            .iter()
            .position(|v| v.version == *version && v.published <= date)
        else {
            return false;
        };
        let Some((effective_index, effective)) =
            self.versions.iter().enumerate().rev().find(|(_, v)| {
                v.published <= date && v.effective_date().is_some_and(|d| d <= date)
            })
        else {
            return false;
        };
        if effective_index > target_index {
            return false;
        }
        let compatible = |a: &Version, b: &Version| a.major == b.major && a.minor == b.minor;
        let withdrawn = |o: &OptOutRecord, approver: &str| {
            o.timestamp <= at
                && o.policy == self.id
                && !o.person.is_empty()
                && (compatible(&o.version, version) || compatible(&o.version, &effective.version))
                && (o.person == person
                    || o.person == approver
                    || matches!(&o.scope, ConsentScope::Group { group: g } if !g.is_empty() && group == Some(g.as_str())))
        };
        records.iter().any(|r| {
            r.timestamp <= at
                && self.validate_record(r).is_ok()
                && r.covers(&self.id, &effective.version, person, group, actor)
                && !opt_outs.iter().any(|o| withdrawn(o, &r.person))
        })
    }
    /// Checks that evidence belongs to this policy and its permitted scope.
    pub fn validate_record(&self, record: &ConsentRecord) -> Result<(), ConsentError> {
        self.validate()?;
        record.validate()?;
        if record.policy != self.id
            || !self.versions.iter().any(|v| {
                v.version == record.version && v.published <= record.timestamp.date_naive()
            })
        {
            return Err(ConsentError::UnknownVersion);
        }
        if self.scope == PolicyScope::IndividualOnly
            && matches!(record.scope, ConsentScope::Group { .. })
        {
            return Err(ConsentError::GroupNotAllowed);
        }
        Ok(())
    }
    /// Checks publisher attestations and version history, not the actual text or review evidence.
    pub fn validate(&self) -> Result<(), ConsentError> {
        if self.id.is_empty() || self.kind.is_empty() || self.versions.is_empty() {
            return Err(ConsentError::Policy("missing identity, kind, or version"));
        }
        let mut seen = HashSet::new();
        for (i, v) in self.versions.iter().enumerate() {
            if v.meaning.is_empty()
                || v.change_log.trim().is_empty()
                || v.effective_date().is_none()
            {
                return Err(ConsentError::Policy(
                    "missing meaning or change log, or date overflow",
                ));
            }
            if v.version.major >= 1 && !v.reviewed {
                return Err(ConsentError::Policy("review required"));
            }
            if !seen.insert(v.version) {
                return Err(ConsentError::Policy("duplicate version"));
            }
            if i > 0
                && (self.versions[i - 1].version >= v.version
                    || self.versions[i - 1].published > v.published)
            {
                return Err(ConsentError::Policy(
                    "versions and publication dates must be ordered",
                ));
            }
            for old in &self.versions[..i] {
                if old.version.major == v.version.major
                    && old.version.minor == v.version.minor
                    && old.meaning != v.meaning
                {
                    return Err(ConsentError::Policy("patch changes meaning"));
                }
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    Adult,
    Child,
    Device,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ConsentScope {
    Individual,
    Group { group: String },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsentRecord {
    pub person: String,
    pub actor: ActorKind,
    pub policy: String,
    pub version: Version,
    pub timestamp: DateTime<Utc>,
    pub scope: ConsentScope,
}
impl ConsentRecord {
    pub fn validate(&self) -> Result<(), ConsentError> {
        if self.actor != ActorKind::Adult {
            return Err(ConsentError::IneligibleActor);
        }
        if self.person.is_empty()
            || self.policy.is_empty()
            || matches!(&self.scope, ConsentScope::Group { group } if group.is_empty())
        {
            return Err(ConsentError::Policy("empty record identity"));
        }
        Ok(())
    }
    /// `group` is a caller-verified membership, and `actor` classifies the approver.
    /// This is a version/scope match, not a historical or opt-out evaluation.
    pub fn covers(
        &self,
        policy: &str,
        version: &Version,
        person: &str,
        group: Option<&str>,
        actor: ActorKind,
    ) -> bool {
        self.validate().is_ok()
            && !person.is_empty()
            && actor == ActorKind::Adult
            && self.policy == policy
            && self.version.major == version.major
            && self.version.minor == version.minor
            && (self.person == person
                || matches!(&self.scope,ConsentScope::Group{group:g} if group == Some(g.as_str())))
    }
}
/// Caller-supplied withdrawal, effective at its timestamp for the specified scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptOutRecord {
    pub person: String,
    pub policy: String,
    pub version: Version,
    pub timestamp: DateTime<Utc>,
    pub scope: ConsentScope,
}
/// Append-only through this API. Durable append-only storage is a caller obligation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConsentHistory {
    records: Vec<ConsentRecord>,
}
impl ConsentHistory {
    pub fn records(&self) -> &[ConsentRecord] {
        &self.records
    }
    pub fn append(&mut self, record: ConsentRecord) -> Result<(), ConsentError> {
        record.validate()?;
        if self
            .records
            .last()
            .is_some_and(|r| r.timestamp > record.timestamp)
        {
            return Err(ConsentError::OutOfOrder);
        }
        self.records.push(record);
        Ok(())
    }
}
impl<'de> Deserialize<'de> for ConsentHistory {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            records: Vec<ConsentRecord>,
        }
        let wire = Wire::deserialize(d)?;
        let mut history = Self::default();
        for r in wire.records {
            history.append(r).map_err(serde::de::Error::custom)?;
        }
        Ok(history)
    }
}
fn atom(name: &str, args: Vec<Term>) -> Sentence {
    Sentence::Atom {
        predicate: name.into(),
        arguments: args,
    }
}
fn lit(s: impl ToString) -> Term {
    Term::String(s.to_string())
}
fn var(s: &str) -> Term {
    Term::Name(s.into())
}
/// Exports facts and forward approval-matching axioms, not temporal coverage.
/// Membership facts must be supplied by the caller; CL uses open-world semantics.
pub fn export_clif(policy: &Policy, records: &[ConsentRecord]) -> Result<Text, ConsentError> {
    policy.validate()?;
    let mut sentences = vec![atom("policy", vec![lit(&policy.id), lit(&policy.kind)])];
    sentences.push(atom(
        "policy-scope",
        vec![
            lit(&policy.id),
            lit(match policy.scope {
                PolicyScope::IndividualOnly => "individual_only",
                PolicyScope::GroupAllowed => "group_allowed",
            }),
        ],
    ));
    for v in &policy.versions {
        sentences.push(atom(
            "policy-version",
            vec![
                lit(&policy.id),
                lit(v.version),
                lit(v.version.major),
                lit(v.version.minor),
                lit(v.published),
                lit(v
                    .effective_date()
                    .ok_or(ConsentError::Policy("date overflow"))?),
                lit(v.reviewed),
                lit(v.privacy_improving),
                lit(&v.meaning),
                lit(&v.change_log),
            ],
        ));
    }
    for region in &policy.regions {
        let (level, custom) = match &region.level {
            ConsentLevel::GuardianRequired => ("guardian_required", ""),
            ConsentLevel::OptIn => ("opt_in", ""),
            ConsentLevel::Other(s) => ("other", s.as_str()),
        };
        sentences.push(atom(
            "region-level",
            vec![
                lit(&policy.id),
                lit(&region.region),
                lit(level),
                lit(custom),
            ],
        ));
        if let Some(n) = &region.notice {
            sentences.push(atom(
                "region-notice",
                vec![lit(&policy.id), lit(&region.region), lit(n)],
            ));
        }
    }
    for r in records {
        policy.validate_record(r)?;
        let (scope, group) = match &r.scope {
            ConsentScope::Individual => ("individual", ""),
            ConsentScope::Group { group } => ("group", group.as_str()),
        };
        sentences.push(atom(
            "consent-record",
            vec![
                lit(&r.person),
                lit(&r.policy),
                lit(r.version),
                lit(r.timestamp.to_rfc3339()),
                lit(scope),
                lit(group),
            ],
        ));
    }
    // Explicitly match an existing record with a target version of the same
    // major/minor. The target patch need not equal the recorded patch.
    for (scope, group_rule) in [("individual", false), ("group", true)] {
        let mut conditions = vec![
            atom(
                "consent-record",
                vec![var("a"), var("p"), var("v"), var("t"), lit(scope), var("g")],
            ),
            atom(
                "policy-version",
                vec![
                    var("p"),
                    var("v"),
                    var("maj"),
                    var("min"),
                    var("d1"),
                    var("e1"),
                    var("r1"),
                    var("i1"),
                    var("m1"),
                    var("c1"),
                ],
            ),
            atom(
                "policy-version",
                vec![
                    var("p"),
                    var("target"),
                    var("maj"),
                    var("min"),
                    var("d2"),
                    var("e2"),
                    var("r2"),
                    var("i2"),
                    var("m2"),
                    var("c2"),
                ],
            ),
        ];
        if group_rule {
            conditions.push(atom("policy-scope", vec![var("p"), lit("group_allowed")]));
            conditions.push(atom("member", vec![var("person"), var("g")]));
        } else {
            conditions.push(Sentence::Equal(var("person"), var("a")));
        }
        let vars = [
            "a", "p", "v", "t", "g", "maj", "min", "d1", "e1", "r1", "i1", "m1", "c1", "target",
            "d2", "e2", "r2", "i2", "m2", "c2", "person",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        sentences.push(Sentence::Forall {
            variables: vars,
            body: Box::new(Sentence::Implies(
                Box::new(Sentence::And(conditions)),
                Box::new(atom(
                    "approval-matches",
                    vec![var("person"), var("p"), var("target"), var("t")],
                )),
            )),
        });
    }
    // Group approvals also cover the approver without a membership assertion.
    let vars = [
        "a", "p", "v", "t", "g", "maj", "min", "d1", "e1", "r1", "i1", "m1", "c1", "target", "d2",
        "e2", "r2", "i2", "m2", "c2",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    sentences.push(Sentence::Forall {
        variables: vars,
        body: Box::new(Sentence::Implies(
            Box::new(Sentence::And(vec![
                atom("policy-scope", vec![var("p"), lit("group_allowed")]),
                atom(
                    "consent-record",
                    vec![
                        var("a"),
                        var("p"),
                        var("v"),
                        var("t"),
                        lit("group"),
                        var("g"),
                    ],
                ),
                atom(
                    "policy-version",
                    vec![
                        var("p"),
                        var("v"),
                        var("maj"),
                        var("min"),
                        var("d1"),
                        var("e1"),
                        var("r1"),
                        var("i1"),
                        var("m1"),
                        var("c1"),
                    ],
                ),
                atom(
                    "policy-version",
                    vec![
                        var("p"),
                        var("target"),
                        var("maj"),
                        var("min"),
                        var("d2"),
                        var("e2"),
                        var("r2"),
                        var("i2"),
                        var("m2"),
                        var("c2"),
                    ],
                ),
            ])),
            Box::new(atom(
                "approval-matches",
                vec![var("a"), var("p"), var("target"), var("t")],
            )),
        )),
    });
    Ok(Text { sentences })
}

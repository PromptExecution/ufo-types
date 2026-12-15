//! Serializable policy and consent evidence. Storage, identity verification,
//! group membership, and enforcement remain the caller's responsibility.
use crate::clif::{Sentence, Term, Text};
use chrono::{DateTime, Days, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The calendar date at an instant in the furthest-ahead timezone (UTC+14), so
/// that nobody is told a policy is unpublished on its publication day.
fn publication_date(at: DateTime<Utc>) -> NaiveDate {
    at.checked_add_signed(Duration::hours(14))
        .unwrap_or(at)
        .date_naive()
}
/// Clock drift tolerated between a record's timestamp and its receipt.
const CLOCK_SKEW_MINUTES: i64 = 5;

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
    /// Whether this version's own notice window contains the date. Publication is
    /// notice and the window is 90 calendar days. Use [`Policy::effective_from`]
    /// for the date a version actually applies within its history.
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
    #[error("record is dated after it was received")]
    FutureDated,
    #[error("a value cannot be rendered as CLIF")]
    Unrenderable,
}
/// A run of versions sharing one major.minor, and therefore one meaning.
struct Line {
    major: u64,
    minor: u64,
    privacy_improving: bool,
    effective: NaiveDate,
}
impl Policy {
    /// Lines in version order. The first version of a line decides its notice
    /// period, so a patch cannot change it. The first release applies on
    /// publication, and no line applies before an earlier one, so a later
    /// improvement cannot cut short a pending change.
    fn lines(&self) -> Vec<Line> {
        let mut lines: Vec<Line> = Vec::new();
        for v in &self.versions {
            let (major, minor) = (v.version.major, v.version.minor);
            if lines.iter().any(|l| l.major == major && l.minor == minor) {
                continue;
            }
            let own = match lines.last() {
                None => v.published,
                Some(previous) => v
                    .effective_date()
                    .unwrap_or(NaiveDate::MAX)
                    .max(previous.effective),
            };
            lines.push(Line {
                major,
                minor,
                privacy_improving: v.privacy_improving,
                effective: own,
            });
        }
        lines
    }
    fn line_index(lines: &[Line], version: &Version) -> Option<usize> {
        lines
            .iter()
            .position(|l| l.major == version.major && l.minor == version.minor)
    }
    /// The date from which a version applies, given the history before it.
    pub fn effective_from(&self, version: &Version) -> Option<NaiveDate> {
        let lines = self.lines();
        Self::line_index(&lines, version).map(|i| lines[i].effective)
    }
    /// Whether `subject` is covered for a published version at an instant, using
    /// the supplied evidence.
    ///
    /// The line that applies at `at` needs an approval of that line, of a newer
    /// published line, or of an older line followed only by privacy
    /// improvements. An opt-out withdraws the approvals made up to it, until the
    /// same person approves again. `group` is a membership of `subject` that the
    /// caller has verified, as are the memberships of approvers and objectors
    /// and an adult's authority to act for a named subject.
    pub fn covers_at(
        &self,
        version: &Version,
        subject: &str,
        group: Option<&str>,
        at: DateTime<Utc>,
        records: &[ConsentRecord],
        opt_outs: &[OptOutRecord],
    ) -> bool {
        if self.validate().is_err() || subject.is_empty() {
            return false;
        }
        let today = publication_date(at);
        if !self
            .versions
            .iter()
            .any(|v| v.version == *version && v.published <= today)
        {
            return false;
        }
        let lines = self.lines();
        let Some(target) = Self::line_index(&lines, version) else {
            return false;
        };
        // The first release applies on its publication date wherever it is read.
        let Some(current) = lines
            .iter()
            .enumerate()
            .rev()
            .find(|(i, l)| l.effective <= if *i == 0 { today } else { at.date_naive() })
            .map(|(i, _)| i)
        else {
            return false;
        };
        if target < current {
            return false;
        }
        records.iter().any(|r| {
            if r.timestamp > at || self.validate_record(r).is_err() {
                return false;
            }
            let Some(approved) = Self::line_index(&lines, &r.version) else {
                return false;
            };
            let applies = match &r.scope {
                ConsentScope::Individual => r.subject_id() == subject,
                ConsentScope::Group { group: g } => {
                    r.person == subject || group == Some(g.as_str())
                }
            };
            let sufficient = approved >= current
                || lines[approved + 1..=current]
                    .iter()
                    .all(|l| l.privacy_improving);
            applies
                && sufficient
                && !opt_outs.iter().any(|o| {
                    let Some(refused) = Self::line_index(&lines, &o.version) else {
                        return false;
                    };
                    o.timestamp <= at
                        && o.policy == self.id
                        && o.validate().is_ok()
                        && (refused <= current.max(target) || refused == approved)
                        && o.withdraws(r, subject)
                })
        })
    }
    /// Checks that evidence belongs to this policy and its permitted scope.
    pub fn validate_record(&self, record: &ConsentRecord) -> Result<(), ConsentError> {
        self.validate()?;
        record.validate()?;
        if record.policy != self.id
            || !self.versions.iter().any(|v| {
                v.version == record.version && v.published <= publication_date(record.timestamp)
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
        let mut regions = HashSet::new();
        if !self
            .regions
            .iter()
            .all(|r| !r.region.is_empty() && regions.insert(&r.region))
        {
            return Err(ConsentError::Policy("empty or repeated region"));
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
            let earlier = &self.versions[..i];
            let same_line = |old: &&PolicyVersion| {
                old.version.major == v.version.major && old.version.minor == v.version.minor
            };
            let ordered = if earlier.iter().any(|old| same_line(&old)) {
                earlier
                    .iter()
                    .filter(same_line)
                    .all(|old| old.version < v.version)
            } else {
                earlier.iter().all(|old| old.version < v.version)
            };
            if !ordered
                || earlier
                    .last()
                    .is_some_and(|old| old.published > v.published)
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
    /// The adult giving the approval.
    pub person: String,
    /// Who an individual approval is about, when it is not the approver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub actor: ActorKind,
    pub policy: String,
    pub version: Version,
    pub timestamp: DateTime<Utc>,
    pub scope: ConsentScope,
}
/// Shared identity rules for approvals and opt-outs.
fn validate_parties(
    person: &str,
    subject: Option<&str>,
    actor: ActorKind,
    policy: &str,
    scope: &ConsentScope,
) -> Result<(), ConsentError> {
    if actor != ActorKind::Adult {
        return Err(ConsentError::IneligibleActor);
    }
    let group = matches!(scope, ConsentScope::Group { .. });
    if person.is_empty()
        || policy.is_empty()
        || matches!(scope, ConsentScope::Group { group } if group.is_empty())
        || subject.is_some_and(|s| s.is_empty() || group)
    {
        return Err(ConsentError::Policy("empty or conflicting record identity"));
    }
    Ok(())
}
impl ConsentRecord {
    /// The person the approval is about.
    pub fn subject_id(&self) -> &str {
        self.subject.as_deref().unwrap_or(&self.person)
    }
    pub fn validate(&self) -> Result<(), ConsentError> {
        validate_parties(
            &self.person,
            self.subject.as_deref(),
            self.actor,
            &self.policy,
            &self.scope,
        )
    }
    /// `group` is a caller-verified membership, and `actor` classifies the approver.
    /// This is a version/scope match only: it does not apply the policy's
    /// permitted scope, its history or opt-outs. Use [`Policy::covers_at`].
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
            && match &self.scope {
                ConsentScope::Individual => self.subject_id() == person,
                ConsentScope::Group { group: g } => {
                    self.person == person || group == Some(g.as_str())
                }
            }
    }
}
/// Caller-supplied withdrawal, effective at its timestamp for the specified scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptOutRecord {
    /// The adult objecting.
    pub person: String,
    /// Who an individual opt-out is about, when it is not the objector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub actor: ActorKind,
    pub policy: String,
    pub version: Version,
    pub timestamp: DateTime<Utc>,
    pub scope: ConsentScope,
}
impl OptOutRecord {
    pub fn validate(&self) -> Result<(), ConsentError> {
        validate_parties(
            &self.person,
            self.subject.as_deref(),
            self.actor,
            &self.policy,
            &self.scope,
        )
    }
    fn subject_id(&self) -> &str {
        self.subject.as_deref().unwrap_or(&self.person)
    }
    /// Whether this opt-out withdraws an approval as it applies to `subject`.
    /// A group opt-out reaches that group's approvals only; an individual one
    /// reaches everything about its subject. Only a strictly later approval by
    /// the objector lifts it.
    fn withdraws(&self, record: &ConsentRecord, subject: &str) -> bool {
        let lifted = record.person == self.person && record.timestamp > self.timestamp;
        match &self.scope {
            ConsentScope::Individual => {
                self.subject_id() == subject && !(lifted && record.subject_id() == subject)
            }
            ConsentScope::Group { .. } => record.scope == self.scope && !lifted,
        }
    }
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
    /// Appends a record received at `received`, rejecting one dated later than
    /// that, which would otherwise block every later append.
    pub fn append(
        &mut self,
        record: ConsentRecord,
        received: DateTime<Utc>,
    ) -> Result<(), ConsentError> {
        if record.timestamp - received > Duration::minutes(CLOCK_SKEW_MINUTES) {
            return Err(ConsentError::FutureDated);
        }
        self.push(record)
    }
    fn push(&mut self, record: ConsentRecord) -> Result<(), ConsentError> {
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
            history.push(r).map_err(serde::de::Error::custom)?;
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
/// Exports facts (including effective dates and opt-outs) and forward
/// approval-matching axioms. It does not axiomatize coverage over time: an
/// `approval-matches` result is not present consent.
/// Membership facts must be supplied by the caller; CL uses open-world semantics.
pub fn export_clif(
    policy: &Policy,
    records: &[ConsentRecord],
    opt_outs: &[OptOutRecord],
) -> Result<Text, ConsentError> {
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
    for v in &policy.versions {
        let effective = policy
            .effective_from(&v.version)
            .ok_or(ConsentError::UnknownVersion)?;
        sentences.push(atom(
            "policy-effective",
            vec![lit(&policy.id), lit(v.version), lit(effective)],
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
        if let Some(subject) = &r.subject {
            sentences.push(atom(
                "consent-subject",
                vec![lit(&r.person), lit(r.timestamp.to_rfc3339()), lit(subject)],
            ));
        }
    }
    for o in opt_outs {
        o.validate()?;
        let (scope, group) = match &o.scope {
            ConsentScope::Individual => ("individual", ""),
            ConsentScope::Group { group } => ("group", group.as_str()),
        };
        sentences.push(atom(
            "opt-out",
            vec![
                lit(&o.person),
                lit(o.subject_id()),
                lit(&o.policy),
                lit(o.version),
                lit(o.timestamp.to_rfc3339()),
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
    let text = Text { sentences };
    text.render().map_err(|_| ConsentError::Unrenderable)?;
    Ok(text)
}

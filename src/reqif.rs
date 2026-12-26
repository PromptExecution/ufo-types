//! ReqIF -> [`crate::mbse::requirements::RequirementGraph`] adapter.
//!
//! Migrated here 2026-09-20 from `kr0ki-core::reqif_adapter` (kr0ki PR
//! #40/#41, originally landed 2026-09-20) per
//! `kr0ki`'s `docs/DESIGN-NOTE-versioned-dialects-and-b00t-loader.md` §3: the
//! Rust orphan rule means a downstream crate cannot `impl Upgrade for
//! RequirementGraph` itself (both the trait and the type are foreign to
//! it), so the bridge has to live where `RequirementGraph` does. Gated
//! behind the `reqif` feature (on by default only in a consumer's own
//! Cargo.toml, not required here) rather than an unconditional dependency:
//! [`reqrs`] is young (created 2026-05-28, pre-1.0, single apparent
//! maintainer) and this crate does not put dependencies of that maturity in
//! its own default feature set — see `Cargo.toml`'s `reqrs` comment. If
//! `reqrs` is replaced later, this is the one module that changes; nothing
//! else in the ecosystem depending on `ufo-types` notices.
//!
//! Parsing itself is [`reqrs`]'s job (decided 2026-09-20, kr0ki
//! `docs/HANDOFF-2026-09-19-reqif-flexo.md`'s "Deliberate boundaries" and
//! [kr0ki#39](https://github.com/PromptExecution/kr0ki/issues/39)): a direct
//! Rust dependency, not a sidecar call to the vendored `reqif-opa-mcp`
//! submodule. This module's job is narrowed to one thing — lower a parsed
//! [`reqrs::model::ReqIfBundle`] onto
//! [`crate::mbse::requirements::RequirementGraph`] — mirroring the mapping
//! already written once in Python for `reqif-opa-mcp`
//! (`reqif_mcp/reqif_parser.py` + `reqif_mcp/normalization.py`,
//! `PromptExecution/reqif-opa-mcp#25`), except the target here is the
//! shared semantic contract, not a bespoke OPA-input schema.
//!
//! Attribute values are keyed by their `<ATTRIBUTE-DEFINITION-*>`
//! `LONG-NAME`, lowercased and snake-cased (`attribute_definition_names`),
//! the same convention `normalization.py::_normalize_spec_object` uses to
//! build its `attrs_map`. A requirement's `title`/`text` are then derived
//! from that map (falling back through `name`/`title`/`key` for `title`,
//! `text`/`description` for `text`) rather than from any ReqIF-standard
//! field, because ReqIF itself has no dedicated title/text elements —
//! everything beyond `IDENTIFIER`/`LONG-NAME` lives in vendor-defined
//! attributes. The prostep ivip naming convention (`ReqIF.Name`,
//! `ReqIF.Text`, …) takes precedence over those plain names; see
//! `STANDARD_TITLE_KEYS` and `TEXT_KEYS`. The source tool's own id,
//! `ReqIF.ForeignID`, is available as `attributes["reqif.foreignid"]`.
//!
//! This is an *adapter* (a one-way lowering from a foreign format this
//! crate does not own the evolution of), not a [`crate::dialect::Upgrade`]
//! impl: ReqIF has its own, externally-owned version axis, unrelated to
//! `ufo-types`' semver. See `crate::dialect`'s module doc for the
//! distinction.

use std::collections::BTreeMap;

use quick_xml::{Reader, events::Event};
use reqrs::ids::{AttributeDefId, EnumValueId, SpecTypeId};
use reqrs::model::{
    AttributeDefinition, AttributeValue, DataType, ReqIfBundle, SpecObject, SpecRelation, SpecType,
};

use crate::mbse::requirements::{
    BaselineIdentity, Provenance, RelationAuthority, Requirement, RequirementError,
    RequirementGraph, RequirementRelation, RequirementRelationKind,
};

// Reserved attribute names, as `normalize_key` spells them. Source: prostep
// ivip "ReqIF Implementation Guide" V1.10, section 2.4 "Naming conventions
// for system attributes" (which asks importers to be forgiving about case):
// https://www.prostep.org/fileadmin/prod-download/ProSTEP_iViP_ImplementationGuide_ReqIF_V1-10_aw.pdf

/// Title attributes that win over a spec object's `LONG-NAME`, which some
/// exporters fill with the requirement's id.
const STANDARD_TITLE_KEYS: &[&str] = &["reqif.name", "reqif.chaptername"];
/// Title attributes used when there is no `LONG-NAME` either.
const PLAIN_TITLE_KEYS: &[&str] = &["name", "title", "key"];
/// Requirement text first, then descriptions; the reserved name leads each pair.
const TEXT_KEYS: &[&str] = &["reqif.text", "text", "reqif.description", "description"];

/// Caller-supplied identity for the baseline a bundle represents. ReqIF has
/// no field that maps onto [`BaselineIdentity::revision`] (an "immutable
/// source revision" is a Flexo/kr0ki concept, not a ReqIF one) — the caller
/// supplies one, e.g. a git commit, an import timestamp, or a content hash
/// of the raw bytes.
#[derive(Debug, Clone)]
pub struct ReqIfAdapterConfig {
    /// Opaque locator for the source artifact (file path, URI, etc.) —
    /// becomes both [`Provenance::source_uri`] and, when the bundle's own
    /// `<REQ-IF-HEADER IDENTIFIER>` is absent, the baseline id.
    pub source_uri: String,
    pub revision: String,
    pub import_artifact_sha256: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReqIfAdapterError {
    #[error("<REQ-IF-CONTENT> element not found")]
    MissingContent,
    #[error(transparent)]
    Graph(#[from] RequirementError),
    #[error(transparent)]
    Parse(#[from] reqrs::ReqIfError),
}

/// Parse raw ReqIF XML bytes and lower the result onto a [`RequirementGraph`]
/// in one call — the combined entry point a caller with only bytes (e.g.
/// `kr0ki-core`'s HTTP/MCP intake boundary) uses instead of calling
/// [`reqrs::ReqIfParser`] and [`bundle_to_requirement_graph`] separately.
/// Keeping this here, not in the caller, is what lets a `reqif`-feature
/// consumer depend on zero `reqrs` API surface directly.
pub fn parse_and_lower(
    bytes: &[u8],
    config: &ReqIfAdapterConfig,
) -> Result<RequirementGraph, ReqIfAdapterError> {
    let bundle = reqrs::ReqIfParser::parse_bytes(bytes)?;
    bundle_to_requirement_graph(&bundle, config)
}

/// Map a parsed [`ReqIfBundle`] onto a [`RequirementGraph`], validating the
/// result before returning it (see [`RequirementGraph::validate`]).
pub fn bundle_to_requirement_graph(
    bundle: &ReqIfBundle,
    config: &ReqIfAdapterConfig,
) -> Result<RequirementGraph, ReqIfAdapterError> {
    let content = bundle
        .core_content
        .as_ref()
        .and_then(|core| core.req_if_content.as_ref())
        .ok_or(ReqIfAdapterError::MissingContent)?;

    let baseline = BaselineIdentity {
        id: bundle
            .header
            .as_ref()
            .map(|header| header.identifier.clone())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| config.source_uri.clone()),
        revision: config.revision.clone(),
        import_artifact_sha256: config.import_artifact_sha256.clone(),
        exported_baseline_sha256: None,
    };
    let provenance = Provenance {
        source_uri: config.source_uri.clone(),
        artifact_sha256: config.import_artifact_sha256.clone(),
        locator: None,
    };

    let spec_types = content.spec_types.as_deref().unwrap_or(&[]);
    let attr_def_names = attribute_definition_names(spec_types);
    let spec_type_names = spec_type_names(spec_types);
    let enum_value_names = enum_value_names(content.data_types.as_deref().unwrap_or(&[]));

    let requirements = content
        .spec_objects
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|spec_object| {
            spec_object_to_requirement(
                spec_object,
                &attr_def_names,
                &spec_type_names,
                &enum_value_names,
                &baseline,
                &provenance,
            )
        })
        .collect();

    let relations = content
        .spec_relations
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|spec_relation| {
            spec_relation_to_requirement_relation(spec_relation, &spec_type_names, &provenance)
        })
        .collect();

    let graph = RequirementGraph {
        baseline,
        requirements,
        evidence: Vec::new(),
        relations,
    };
    graph.validate()?;
    Ok(graph)
}

fn attribute_definition_common(def: &AttributeDefinition) -> &reqrs::model::AttributeDefCommon {
    match def {
        AttributeDefinition::String(d) => &d.common,
        AttributeDefinition::Boolean(d) => &d.common,
        AttributeDefinition::Integer(d) => &d.common,
        AttributeDefinition::Real(d) => &d.common,
        AttributeDefinition::Date(d) => &d.common,
        AttributeDefinition::Xhtml(d) => &d.common,
        AttributeDefinition::Enumeration(d) => &d.common,
    }
}

fn spec_type_common(spec_type: &SpecType) -> &reqrs::model::SpecTypeCommon {
    match spec_type {
        SpecType::SpecObject(t) => &t.common,
        SpecType::Specification(t) => &t.common,
        SpecType::SpecRelation(t) => &t.common,
        SpecType::RelationGroup(t) => &t.common,
    }
}

/// `<ATTRIBUTE-DEFINITION-*>` id -> normalized `LONG-NAME`, flattened across
/// every `<SPEC-TYPES>` entry. Mirrors `attr_defs_map` in
/// `reqif_mcp/normalization.py`.
fn attribute_definition_names(spec_types: &[SpecType]) -> BTreeMap<AttributeDefId, String> {
    spec_types
        .iter()
        .flat_map(|spec_type| spec_type_common(spec_type).spec_attributes.iter().flatten())
        .filter_map(|def| {
            let long_name = attribute_definition_common(def).long_name.as_deref()?;
            Some((def.identifier().clone(), normalize_key(long_name)))
        })
        .collect()
}

/// `<SPEC-TYPES>` id -> normalized `LONG-NAME`. Used to recover a
/// requirement's subtype and a relation's [`RequirementRelationKind`] when
/// no more specific attribute carries that information.
fn spec_type_names(spec_types: &[SpecType]) -> BTreeMap<SpecTypeId, String> {
    spec_types
        .iter()
        .map(|spec_type| {
            let common = spec_type_common(spec_type);
            let name = common.long_name.as_deref().unwrap_or_default();
            (common.identifier.clone(), normalize_key(name))
        })
        .collect()
}

/// `<ENUM-VALUE>` id -> its human-readable value. `LONG-NAME` is the ReqIF
/// display value; `KEY` is a vendor-stable fallback when no long name exists.
fn enum_value_names(data_types: &[DataType]) -> BTreeMap<EnumValueId, String> {
    data_types
        .iter()
        .filter_map(|data_type| match data_type {
            DataType::Enumeration(data_type) => data_type.specified_values.as_deref(),
            _ => None,
        })
        .flatten()
        .filter_map(|value| {
            value
                .long_name
                .as_deref()
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .or_else(|| (!value.key.is_empty()).then(|| value.key.clone()))
                .map(|name| (value.identifier.clone(), name))
        })
        .collect()
}

fn normalize_key(s: &str) -> String {
    s.to_lowercase().replace([' ', '-'], "_")
}

fn attribute_value_string(
    value: &AttributeValue,
    enum_value_names: &BTreeMap<EnumValueId, String>,
) -> String {
    match value {
        AttributeValue::String(v) => v.value.clone(),
        AttributeValue::Boolean(v) => v.value.to_string(),
        AttributeValue::Integer(v) => v.value.clone(),
        AttributeValue::Real(v) => v.value.clone(),
        AttributeValue::Date(v) => v.value.clone(),
        AttributeValue::Xhtml(v) => v.the_value_raw.clone(),
        AttributeValue::Enumeration(v) => v
            .values
            .iter()
            .map(|id| {
                enum_value_names
                    .get(id)
                    .map(String::as_str)
                    .unwrap_or_else(|| id.as_str())
            })
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// The readable text of an XHTML attribute value: markup dropped, entities
/// resolved, one line per block element. Returns the value unchanged when it
/// cannot be read as XML, so no requirement text is lost.
fn xhtml_to_plain_text(xhtml: &str) -> String {
    let mut reader = Reader::from_str(xhtml);
    let mut plain = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Text(text)) => match text.unescape() {
                // A line break in the source is only a space in XHTML.
                Ok(text) => plain.push_str(&text.replace(['\r', '\n'], " ")),
                Err(_) => return xhtml.to_owned(),
            },
            Ok(Event::CData(data)) => plain.push_str(&String::from_utf8_lossy(&data)),
            Ok(Event::Start(tag) | Event::Empty(tag)) => {
                plain.push_str(xhtml_separator(tag.local_name().as_ref()));
            }
            Ok(Event::End(tag)) => plain.push_str(xhtml_separator(tag.local_name().as_ref())),
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(_) => return xhtml.to_owned(),
        }
    }
    plain
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// What keeps the text on either side of an XHTML tag apart.
fn xhtml_separator(tag: &[u8]) -> &'static str {
    match tag {
        b"address" | b"blockquote" | b"br" | b"caption" | b"dd" | b"div" | b"dl" | b"dt"
        | b"h1" | b"h2" | b"h3" | b"h4" | b"h5" | b"h6" | b"hr" | b"li" | b"ol" | b"p" | b"pre"
        | b"table" | b"tr" | b"ul" => "\n",
        b"td" | b"th" => " ",
        _ => "",
    }
}

fn spec_object_to_requirement(
    spec_object: &SpecObject,
    attr_def_names: &BTreeMap<AttributeDefId, String>,
    spec_type_names: &BTreeMap<SpecTypeId, String>,
    enum_value_names: &BTreeMap<EnumValueId, String>,
    baseline: &BaselineIdentity,
    provenance: &Provenance,
) -> Requirement {
    let mut attributes = BTreeMap::new();
    // `title` and `text` are plain; `attributes` keeps XHTML as it arrived.
    let mut plain_attributes = BTreeMap::new();
    for value in &spec_object.attributes {
        if let Some(key) = attr_def_names.get(value.definition_ref()) {
            let raw = attribute_value_string(value, enum_value_names);
            let plain = match value {
                AttributeValue::Xhtml(_) => xhtml_to_plain_text(&raw),
                _ => raw.clone(),
            };
            attributes.insert(key.clone(), raw);
            plain_attributes.insert(key.clone(), plain);
        }
    }

    // ReqIF's required SPEC-OBJECT-TYPE-REF is the canonical subtype when a
    // vendor did not provide a populated `subtypes` or `type` attribute.
    if !["subtypes", "type"]
        .into_iter()
        .any(|key| attributes.get(key).is_some_and(|value| !value.is_empty()))
    {
        if let Some(name) = spec_type_names
            .get(&spec_object.spec_object_type)
            .filter(|name| !name.is_empty())
        {
            attributes.insert("subtypes".to_string(), name.clone());
        }
    }

    let title = first_non_empty_attribute(&plain_attributes, STANDARD_TITLE_KEYS)
        .or_else(|| spec_object.long_name.clone().filter(|s| !s.is_empty()))
        .or_else(|| first_non_empty_attribute(&plain_attributes, PLAIN_TITLE_KEYS))
        .unwrap_or_else(|| spec_object.identifier.as_str().to_string());

    let text = first_non_empty_attribute(&plain_attributes, TEXT_KEYS).unwrap_or_default();

    Requirement {
        id: spec_object.identifier.as_str().to_string(),
        title,
        text,
        baseline: baseline.clone(),
        provenance: provenance.clone(),
        attributes,
        evidence: Vec::new(),
    }
}

fn first_non_empty_attribute(
    attributes: &BTreeMap<String, String>,
    keys: &[&str],
) -> Option<String> {
    keys.iter()
        .filter_map(|key| attributes.get(*key))
        .find(|value| !value.is_empty())
        .cloned()
}

fn spec_relation_to_requirement_relation(
    spec_relation: &SpecRelation,
    spec_type_names: &BTreeMap<SpecTypeId, String>,
    provenance: &Provenance,
) -> RequirementRelation {
    let kind = spec_type_names
        .get(&spec_relation.relation_type)
        .and_then(|name| relation_kind_from_name(name))
        .unwrap_or(RequirementRelationKind::Traces);

    RequirementRelation {
        id: spec_relation.identifier.as_str().to_string(),
        source: spec_relation.source.as_str().to_string(),
        target: spec_relation.target.as_str().to_string(),
        kind,
        authority: RelationAuthority::Asserted,
        provenance: provenance.clone(),
        promotion: None,
    }
}

/// Maps a normalized `<SPEC-RELATION-TYPE LONG-NAME>` onto the shared
/// [`RequirementRelationKind`] vocabulary. Unrecognized names fall back to
/// [`RequirementRelationKind::Traces`] in the caller, the same "don't lose
/// the edge, don't overclaim its meaning" default
/// `normalization.py::_extract_subtypes` uses for an unknown requirement
/// subtype (`GENERAL`).
fn relation_kind_from_name(name: &str) -> Option<RequirementRelationKind> {
    use RequirementRelationKind::*;
    Some(match name {
        "contains" => Contains,
        "derives" | "derive" | "derived_from" => Derives,
        "refines" => Refines,
        "requires" => Requires,
        "satisfies" => Satisfies,
        "verifies" => Verifies,
        "implements" => Implements,
        "traces" => Traces,
        "allocated_to" | "allocatedto" => AllocatedTo,
        "precedes" => Precedes,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqrs::ReqIfParser;

    /// Two spec objects (one carrying `Name`/`Text`/`Key` attributes, one
    /// carrying only a `LONG-NAME`) plus one `derives` relation between
    /// them. Exercises the full parse -> map path, not a hand-built bundle.
    const FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<REQ-IF xmlns="http://www.omg.org/spec/ReqIF/20110401/reqif.xsd">
  <THE-HEADER>
    <REQ-IF-HEADER IDENTIFIER="BASELINE-TEST">
      <TITLE>Adapter test baseline</TITLE>
    </REQ-IF-HEADER>
  </THE-HEADER>
  <CORE-CONTENT>
    <REQ-IF-CONTENT>
      <DATATYPES>
        <DATATYPE-DEFINITION-STRING IDENTIFIER="DT-STRING" LONG-NAME="String"/>
        <DATATYPE-DEFINITION-ENUMERATION IDENTIFIER="DT-STATUS" LONG-NAME="Status">
          <SPECIFIED-VALUES>
            <ENUM-VALUE IDENTIFIER="EV-ACTIVE" LONG-NAME="Active">
              <PROPERTIES><EMBEDDED-VALUE KEY="active"/></PROPERTIES>
            </ENUM-VALUE>
          </SPECIFIED-VALUES>
        </DATATYPE-DEFINITION-ENUMERATION>
      </DATATYPES>
      <SPEC-TYPES>
        <SPEC-OBJECT-TYPE IDENTIFIER="ST-REQUIREMENT" LONG-NAME="Requirement">
          <SPEC-ATTRIBUTES>
            <ATTRIBUTE-DEFINITION-STRING IDENTIFIER="AD-KEY" LONG-NAME="Key">
              <TYPE><DATATYPE-DEFINITION-STRING-REF>DT-STRING</DATATYPE-DEFINITION-STRING-REF></TYPE>
            </ATTRIBUTE-DEFINITION-STRING>
            <ATTRIBUTE-DEFINITION-STRING IDENTIFIER="AD-TEXT" LONG-NAME="Text">
              <TYPE><DATATYPE-DEFINITION-STRING-REF>DT-STRING</DATATYPE-DEFINITION-STRING-REF></TYPE>
            </ATTRIBUTE-DEFINITION-STRING>
            <ATTRIBUTE-DEFINITION-STRING IDENTIFIER="AD-NAME" LONG-NAME="Name">
              <TYPE><DATATYPE-DEFINITION-STRING-REF>DT-STRING</DATATYPE-DEFINITION-STRING-REF></TYPE>
            </ATTRIBUTE-DEFINITION-STRING>
            <ATTRIBUTE-DEFINITION-STRING IDENTIFIER="AD-TITLE" LONG-NAME="Title">
              <TYPE><DATATYPE-DEFINITION-STRING-REF>DT-STRING</DATATYPE-DEFINITION-STRING-REF></TYPE>
            </ATTRIBUTE-DEFINITION-STRING>
            <ATTRIBUTE-DEFINITION-STRING IDENTIFIER="AD-DESCRIPTION" LONG-NAME="Description">
              <TYPE><DATATYPE-DEFINITION-STRING-REF>DT-STRING</DATATYPE-DEFINITION-STRING-REF></TYPE>
            </ATTRIBUTE-DEFINITION-STRING>
            <ATTRIBUTE-DEFINITION-ENUMERATION IDENTIFIER="AD-STATUS" LONG-NAME="Status">
              <TYPE><DATATYPE-DEFINITION-ENUMERATION-REF>DT-STATUS</DATATYPE-DEFINITION-ENUMERATION-REF></TYPE>
            </ATTRIBUTE-DEFINITION-ENUMERATION>
          </SPEC-ATTRIBUTES>
        </SPEC-OBJECT-TYPE>
        <SPEC-RELATION-TYPE IDENTIFIER="ST-DERIVES" LONG-NAME="Derives"/>
      </SPEC-TYPES>
      <SPEC-OBJECTS>
        <SPEC-OBJECT IDENTIFIER="REQ-1" LONG-NAME="Encryption at rest">
          <TYPE><SPEC-OBJECT-TYPE-REF>ST-REQUIREMENT</SPEC-OBJECT-TYPE-REF></TYPE>
          <VALUES>
            <ATTRIBUTE-VALUE-STRING THE-VALUE="ENC-001">
              <DEFINITION><ATTRIBUTE-DEFINITION-STRING-REF>AD-KEY</ATTRIBUTE-DEFINITION-STRING-REF></DEFINITION>
            </ATTRIBUTE-VALUE-STRING>
            <ATTRIBUTE-VALUE-STRING THE-VALUE="System shall encrypt data at rest.">
              <DEFINITION><ATTRIBUTE-DEFINITION-STRING-REF>AD-TEXT</ATTRIBUTE-DEFINITION-STRING-REF></DEFINITION>
            </ATTRIBUTE-VALUE-STRING>
            <ATTRIBUTE-VALUE-ENUMERATION>
              <VALUES><ENUM-VALUE-REF>EV-ACTIVE</ENUM-VALUE-REF></VALUES>
              <DEFINITION><ATTRIBUTE-DEFINITION-ENUMERATION-REF>AD-STATUS</ATTRIBUTE-DEFINITION-ENUMERATION-REF></DEFINITION>
            </ATTRIBUTE-VALUE-ENUMERATION>
          </VALUES>
        </SPEC-OBJECT>
        <SPEC-OBJECT IDENTIFIER="REQ-2">
          <TYPE><SPEC-OBJECT-TYPE-REF>ST-REQUIREMENT</SPEC-OBJECT-TYPE-REF></TYPE>
          <VALUES>
            <ATTRIBUTE-VALUE-STRING THE-VALUE="">
              <DEFINITION><ATTRIBUTE-DEFINITION-STRING-REF>AD-NAME</ATTRIBUTE-DEFINITION-STRING-REF></DEFINITION>
            </ATTRIBUTE-VALUE-STRING>
            <ATTRIBUTE-VALUE-STRING THE-VALUE="Derived encryption">
              <DEFINITION><ATTRIBUTE-DEFINITION-STRING-REF>AD-TITLE</ATTRIBUTE-DEFINITION-STRING-REF></DEFINITION>
            </ATTRIBUTE-VALUE-STRING>
            <ATTRIBUTE-VALUE-STRING THE-VALUE="ENC-001-DERIVED">
              <DEFINITION><ATTRIBUTE-DEFINITION-STRING-REF>AD-KEY</ATTRIBUTE-DEFINITION-STRING-REF></DEFINITION>
            </ATTRIBUTE-VALUE-STRING>
            <ATTRIBUTE-VALUE-STRING THE-VALUE="">
              <DEFINITION><ATTRIBUTE-DEFINITION-STRING-REF>AD-TEXT</ATTRIBUTE-DEFINITION-STRING-REF></DEFINITION>
            </ATTRIBUTE-VALUE-STRING>
            <ATTRIBUTE-VALUE-STRING THE-VALUE="Derived encryption must remain protected.">
              <DEFINITION><ATTRIBUTE-DEFINITION-STRING-REF>AD-DESCRIPTION</ATTRIBUTE-DEFINITION-STRING-REF></DEFINITION>
            </ATTRIBUTE-VALUE-STRING>
          </VALUES>
        </SPEC-OBJECT>
      </SPEC-OBJECTS>
      <SPEC-RELATIONS>
        <SPEC-RELATION IDENTIFIER="REL-1">
          <TYPE><SPEC-RELATION-TYPE-REF>ST-DERIVES</SPEC-RELATION-TYPE-REF></TYPE>
          <SOURCE><SPEC-OBJECT-REF>REQ-2</SPEC-OBJECT-REF></SOURCE>
          <TARGET><SPEC-OBJECT-REF>REQ-1</SPEC-OBJECT-REF></TARGET>
        </SPEC-RELATION>
      </SPEC-RELATIONS>
    </REQ-IF-CONTENT>
  </CORE-CONTENT>
</REQ-IF>"#;

    fn config() -> ReqIfAdapterConfig {
        ReqIfAdapterConfig {
            source_uri: "test://fixture.reqif".to_string(),
            revision: "rev-1".to_string(),
            import_artifact_sha256: Some("deadbeef".to_string()),
        }
    }

    #[test]
    fn maps_baseline_from_header_identifier() {
        let bundle = ReqIfParser::parse_str(FIXTURE).unwrap();
        let graph = bundle_to_requirement_graph(&bundle, &config()).unwrap();
        assert_eq!(graph.baseline.id, "BASELINE-TEST");
        assert_eq!(graph.baseline.revision, "rev-1");
        assert_eq!(
            graph.baseline.import_artifact_sha256.as_deref(),
            Some("deadbeef")
        );
    }

    #[test]
    fn maps_spec_object_long_name_and_attributes_to_title_and_text() {
        let bundle = ReqIfParser::parse_str(FIXTURE).unwrap();
        let graph = bundle_to_requirement_graph(&bundle, &config()).unwrap();

        let req1 = graph.requirements.iter().find(|r| r.id == "REQ-1").unwrap();
        assert_eq!(req1.title, "Encryption at rest");
        assert_eq!(req1.text, "System shall encrypt data at rest.");
        assert_eq!(
            req1.attributes.get("key").map(String::as_str),
            Some("ENC-001")
        );
        assert_eq!(
            req1.attributes.get("status").map(String::as_str),
            Some("Active")
        );
        assert_eq!(req1.provenance.source_uri, "test://fixture.reqif");
    }

    #[test]
    fn retains_object_type_as_subtype_when_vendor_attributes_are_absent() {
        let bundle = ReqIfParser::parse_str(FIXTURE).unwrap();
        let graph = bundle_to_requirement_graph(&bundle, &config()).unwrap();

        let req2 = graph.requirements.iter().find(|r| r.id == "REQ-2").unwrap();
        assert_eq!(
            req2.attributes.get("subtypes").map(String::as_str),
            Some("requirement")
        );
    }

    #[test]
    fn skips_empty_title_and_text_attributes_when_falling_back() {
        let bundle = ReqIfParser::parse_str(FIXTURE).unwrap();
        let graph = bundle_to_requirement_graph(&bundle, &config()).unwrap();

        let req2 = graph.requirements.iter().find(|r| r.id == "REQ-2").unwrap();
        assert_eq!(req2.title, "Derived encryption");
        assert_eq!(req2.text, "Derived encryption must remain protected.");
    }

    /// One spec object with no `LONG-NAME`, whose attributes are the given
    /// `(kind, name, value)` triples: `kind` is `STRING` or `XHTML`.
    fn single_requirement(attributes: &[(&str, &str, &str)]) -> Requirement {
        let mut definitions = String::new();
        let mut values = String::new();
        for (index, (kind, name, value)) in attributes.iter().enumerate() {
            definitions.push_str(&format!(
                r#"<ATTRIBUTE-DEFINITION-{kind} IDENTIFIER="AD-{index}" LONG-NAME="{name}">
                  <TYPE><DATATYPE-DEFINITION-{kind}-REF>DT-{kind}</DATATYPE-DEFINITION-{kind}-REF></TYPE>
                </ATTRIBUTE-DEFINITION-{kind}>"#
            ));
            let definition = format!(
                "<DEFINITION><ATTRIBUTE-DEFINITION-{kind}-REF>AD-{index}</ATTRIBUTE-DEFINITION-{kind}-REF></DEFINITION>"
            );
            values.push_str(&if *kind == "XHTML" {
                format!(
                    "<ATTRIBUTE-VALUE-XHTML>{definition}<THE-VALUE>{value}</THE-VALUE></ATTRIBUTE-VALUE-XHTML>"
                )
            } else {
                format!(
                    r#"<ATTRIBUTE-VALUE-STRING THE-VALUE="{value}">{definition}</ATTRIBUTE-VALUE-STRING>"#
                )
            });
        }
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<REQ-IF xmlns="http://www.omg.org/spec/ReqIF/20110401/reqif.xsd" xmlns:reqif-xhtml="http://www.w3.org/1999/xhtml">
  <THE-HEADER><REQ-IF-HEADER IDENTIFIER="STANDARD-NAMES"></REQ-IF-HEADER></THE-HEADER>
  <CORE-CONTENT>
    <REQ-IF-CONTENT>
      <DATATYPES>
        <DATATYPE-DEFINITION-STRING IDENTIFIER="DT-STRING" LONG-NAME="String"/>
        <DATATYPE-DEFINITION-XHTML IDENTIFIER="DT-XHTML" LONG-NAME="XHTML"/>
      </DATATYPES>
      <SPEC-TYPES>
        <SPEC-OBJECT-TYPE IDENTIFIER="ST-REQUIREMENT" LONG-NAME="Requirement">
          <SPEC-ATTRIBUTES>{definitions}</SPEC-ATTRIBUTES>
        </SPEC-OBJECT-TYPE>
      </SPEC-TYPES>
      <SPEC-OBJECTS>
        <SPEC-OBJECT IDENTIFIER="REQ-1">
          <TYPE><SPEC-OBJECT-TYPE-REF>ST-REQUIREMENT</SPEC-OBJECT-TYPE-REF></TYPE>
          <VALUES>{values}</VALUES>
        </SPEC-OBJECT>
      </SPEC-OBJECTS>
    </REQ-IF-CONTENT>
  </CORE-CONTENT>
</REQ-IF>"#
        );
        parse_and_lower(xml.as_bytes(), &config())
            .unwrap()
            .requirements
            .remove(0)
    }

    #[test]
    fn maps_standard_reqif_attribute_names_to_title_and_text() {
        let req = single_requirement(&[
            ("STRING", "ReqIF.ForeignID", "PUMP-7"),
            ("STRING", "ReqIF.Name", "Pump cut-off"),
            ("STRING", "ReqIF.Text", "The pump shall stop when dry."),
        ]);
        assert_eq!(req.title, "Pump cut-off");
        assert_eq!(req.text, "The pump shall stop when dry.");
        assert_eq!(
            req.attributes.get("reqif.foreignid").map(String::as_str),
            Some("PUMP-7")
        );
    }

    #[test]
    fn standard_attribute_names_win_over_the_plain_names() {
        let req = single_requirement(&[
            ("STRING", "Name", "plain name"),
            ("STRING", "Text", "plain text"),
            ("STRING", "Description", "plain description"),
            ("STRING", "ReqIF.Description", "standard description"),
            ("STRING", "ReqIF.ChapterName", "standard chapter"),
            ("STRING", "ReqIF.Name", "standard name"),
            ("STRING", "ReqIF.Text", "standard text"),
        ]);
        assert_eq!(req.title, "standard name");
        assert_eq!(req.text, "standard text");
    }

    #[test]
    fn standard_name_wins_over_long_name_and_long_name_over_the_plain_names() {
        let title = |xml: &str| {
            let graph = parse_and_lower(xml.as_bytes(), &config()).unwrap();
            graph.requirements[0].title.clone()
        };
        // In FIXTURE, REQ-1 has both a LONG-NAME and a `Key` value, ENC-001.
        assert_eq!(title(FIXTURE), "Encryption at rest");
        assert_eq!(
            title(&FIXTURE.replace(r#"LONG-NAME="Key""#, r#"LONG-NAME="ReqIF.Name""#)),
            "ENC-001"
        );
    }

    #[test]
    fn requirement_text_wins_over_any_description() {
        let req = single_requirement(&[
            ("STRING", "ReqIF.Description", "standard description"),
            ("STRING", "Text", "plain text"),
        ]);
        assert_eq!(req.text, "plain text");
    }

    #[test]
    fn falls_back_to_chapter_name_and_description_when_name_and_text_are_empty() {
        let req = single_requirement(&[
            ("XHTML", "ReqIF.Name", "<reqif-xhtml:div/>"),
            ("STRING", "ReqIF.ChapterName", "Pump safety"),
            ("XHTML", "ReqIF.Text", "<reqif-xhtml:div/>"),
            ("STRING", "ReqIF.Description", "About the pump."),
        ]);
        assert_eq!(req.title, "Pump safety");
        assert_eq!(req.text, "About the pump.");
    }

    #[test]
    fn xhtml_title_and_text_are_plain_while_attributes_keep_the_markup() {
        let markup = "<reqif-xhtml:div><reqif-xhtml:p>Stop <reqif-xhtml:b>with</reqif-xhtml:b>in\n   5&#160;s if p &lt; 2.</reqif-xhtml:p><reqif-xhtml:ul><reqif-xhtml:li>one</reqif-xhtml:li><reqif-xhtml:li>two<reqif-xhtml:br/>lines</reqif-xhtml:li></reqif-xhtml:ul></reqif-xhtml:div>";
        let req = single_requirement(&[
            (
                "XHTML",
                "ReqIF.Name",
                "<reqif-xhtml:div>Pump cut-off</reqif-xhtml:div>",
            ),
            ("XHTML", "ReqIF.Text", markup),
        ]);
        assert_eq!(req.title, "Pump cut-off");
        assert_eq!(req.text, "Stop within 5 s if p < 2.\none\ntwo\nlines");
        assert_eq!(
            req.attributes.get("reqif.text").map(String::as_str),
            Some(markup)
        );
    }

    #[test]
    fn string_text_that_looks_like_markup_is_left_alone() {
        let req = single_requirement(&[("STRING", "ReqIF.Text", "Emit &lt;b&gt;OK&lt;/b&gt;.")]);
        assert_eq!(req.text, "Emit <b>OK</b>.");
    }

    #[test]
    fn uses_enum_key_then_identifier_when_long_name_is_unavailable() {
        let bundle = ReqIfParser::parse_str(&FIXTURE.replace(r#"LONG-NAME="Active""#, "")).unwrap();
        let graph = bundle_to_requirement_graph(&bundle, &config()).unwrap();
        assert_eq!(
            graph.requirements[0]
                .attributes
                .get("status")
                .map(String::as_str),
            Some("active")
        );

        let bundle = ReqIfParser::parse_str(&FIXTURE.replace(
            ">EV-ACTIVE</ENUM-VALUE-REF>",
            ">EV-UNKNOWN</ENUM-VALUE-REF>",
        ))
        .unwrap();
        let graph = bundle_to_requirement_graph(&bundle, &config()).unwrap();
        assert_eq!(
            graph.requirements[0]
                .attributes
                .get("status")
                .map(String::as_str),
            Some("EV-UNKNOWN")
        );
    }

    #[test]
    fn maps_spec_relation_to_requirement_relation_with_kind_from_relation_type() {
        let bundle = ReqIfParser::parse_str(FIXTURE).unwrap();
        let graph = bundle_to_requirement_graph(&bundle, &config()).unwrap();

        assert_eq!(graph.relations.len(), 1);
        let rel = &graph.relations[0];
        assert_eq!(rel.id, "REL-1");
        assert_eq!(rel.source, "REQ-2");
        assert_eq!(rel.target, "REQ-1");
        assert_eq!(rel.kind, RequirementRelationKind::Derives);
        assert!(rel.authority.is_asserted());
    }

    #[test]
    fn returned_graph_passes_validation() {
        let bundle = ReqIfParser::parse_str(FIXTURE).unwrap();
        let graph = bundle_to_requirement_graph(&bundle, &config()).unwrap();
        assert!(graph.validate().is_ok());
    }

    #[test]
    fn missing_content_is_a_typed_error() {
        let bundle = ReqIfParser::parse_str(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<REQ-IF xmlns="http://www.omg.org/spec/ReqIF/20110401/reqif.xsd">
  <THE-HEADER><REQ-IF-HEADER IDENTIFIER="EMPTY"></REQ-IF-HEADER></THE-HEADER>
</REQ-IF>"#,
        )
        .unwrap();
        let err = bundle_to_requirement_graph(&bundle, &config()).unwrap_err();
        assert!(matches!(err, ReqIfAdapterError::MissingContent));
    }

    #[test]
    fn unrecognized_relation_type_name_falls_back_to_traces() {
        let xml = FIXTURE.replace(
            r#"LONG-NAME="Derives""#,
            r#"LONG-NAME="Custom Vendor Link""#,
        );
        let bundle = ReqIfParser::parse_str(&xml).unwrap();
        let graph = bundle_to_requirement_graph(&bundle, &config()).unwrap();
        assert_eq!(graph.relations[0].kind, RequirementRelationKind::Traces);
    }

    #[test]
    fn parse_and_lower_matches_the_separate_parse_then_map_path() {
        let bundle = ReqIfParser::parse_str(FIXTURE).unwrap();
        let expected = bundle_to_requirement_graph(&bundle, &config()).unwrap();

        let actual = parse_and_lower(FIXTURE.as_bytes(), &config()).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn parse_and_lower_surfaces_a_parse_error_for_malformed_xml() {
        let err = parse_and_lower(b"<REQ-IF><CORE-CONTENT>", &config()).unwrap_err();
        assert!(matches!(err, ReqIfAdapterError::Parse(_)));
    }
}
/// Bounded byte-preserving archive intake; semantic ReqIF validation is separate.
#[cfg(feature = "reqif-archive")]
pub mod archive;

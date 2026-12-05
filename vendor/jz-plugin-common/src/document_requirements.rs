//! Deterministic, local-only contract and evaluator for document requirements.
//!
//! This module contains a generic rule language. It has no immigration policy,
//! filesystem, network, product, or provider behavior.

use chrono::NaiveDate;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use thiserror::Error;

/// Stable payload schema identifier.
pub const DOCUMENT_REQUIREMENTS_SCHEMA: &str = "jz.document_requirements.v1";
/// Stable evaluation report schema identifier.
pub const EVALUATION_REPORT_SCHEMA: &str = "jz.document_requirements.evaluation.v1";

const MAX_PAYLOAD_BYTES: usize = 1_048_576;
const MAX_JSON_DEPTH: usize = 32;
const MAX_JSON_NODES: usize = 50_000;
const MAX_CONTAINER_ITEMS: usize = 10_000;
const MAX_STRING_BYTES: usize = 16_384;
const MAX_REQUIREMENTS: usize = 5_000;
const MAX_INPUTS: usize = 5_000;
const MAX_EVIDENCE_REFS: usize = 256;
const MAX_CONDITION_DEPTH: usize = 32;
const MAX_CONDITION_NODES: usize = 1_024;
const MAX_FACTS: usize = 50_000;
const MAX_REPEAT_AXES: usize = 5_000;
const MAX_REPEAT_INSTANCES: usize = 50_000;
const MAX_FULFILLMENT_NODES: usize = 256;
const MAX_FULFILLMENT_DEPTH: usize = 32;
const MAX_FULFILLMENT_COUNT: u32 = 10_000;
const MAX_EVALUATION_ROWS: usize = 100_000;
const MAX_EVALUATION_WORK_UNITS: usize = 2_000_000;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const PAYLOAD_HASH_PREFIX: &[u8] = b"jz.document_requirements.v1\0";
const RESULT_HASH_PREFIX: &[u8] = b"jz.document_requirements.evaluation.v1\0";

/// Errors returned when untrusted JSON is malformed or outside the v1 contract.
#[derive(Debug, Error)]
pub enum ValidationError {
    #[error("payload exceeds the {MAX_PAYLOAD_BYTES}-byte limit")]
    PayloadTooLarge,
    #[error("invalid JSON payload: {0}")]
    InvalidJson(String),
    #[error("payload contains a duplicate JSON object key")]
    DuplicateJsonKey,
    #[error("payload exceeds the JSON depth limit")]
    JsonTooDeep,
    #[error("payload exceeds the JSON entry limit")]
    TooManyJsonEntries,
    #[error("payload contains a string exceeding the {MAX_STRING_BYTES}-byte limit")]
    StringTooLarge,
    #[error("floating point and unsafe integer values are not supported")]
    UnsupportedNumber,
    #[error("payload does not match the document requirements v1 contract: {0}")]
    InvalidPayload(String),
    #[error("canonical JSON encoding failed: {0}")]
    CanonicalEncoding(String),
}

/// The typed payload accepted by [`validate`].
///
/// Array order is significant. Object property order and insignificant JSON
/// whitespace are not significant for the payload digest.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentRequirementsPayload {
    pub schema: String,
    pub document_list_id: String,
    pub scope: ApplicabilityScope,
    pub inputs: Vec<FactDefinition>,
    pub requirements: Vec<RequirementRule>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicabilityScope {
    pub family_id: String,
    pub pathway_ids: Vec<String>,
    pub stages: Vec<String>,
    pub jurisdictions: Vec<String>,
    pub locales: Vec<String>,
    pub coverage: ScopeCoverage,
    pub effective_from: Option<NaiveDate>,
    pub effective_until: Option<NaiveDate>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeCoverage {
    Complete,
    Partial,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FactDefinition {
    pub path: String,
    pub value_type: FactType,
    pub scope: InputScope,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FactType {
    Boolean,
    Integer,
    String,
    Date,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputScope {
    Case,
    Occurrence { axis_id: String },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequirementRule {
    pub requirement_id: String,
    pub document_type: String,
    pub label: String,
    pub requirement_class: RequirementClass,
    pub subject: SubjectApplicability,
    pub when: Option<Condition>,
    pub repeat: Option<RepeatAxis>,
    pub evidence_refs: Vec<EvidenceRef>,
    pub exceptions: Vec<ExceptionRule>,
    pub fulfillment: Fulfillment,
    pub official_submission: OfficialSubmission,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubjectScope {
    Case,
    Person,
    Organization,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SubjectApplicability {
    pub scope: SubjectScope,
    pub roles: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementClass {
    Required,
    Conditional,
    Optional,
    OnRequest,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepeatAxis {
    pub axis_id: String,
    pub dedupe_key: RepeatDedupeKey,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatDedupeKey {
    SubjectAndOccurrence,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExceptionEffect {
    NotApplicable,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExceptionRule {
    pub exception_id: String,
    pub effect: ExceptionEffect,
    pub when: Condition,
    pub evidence_refs: Vec<EvidenceRef>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Fulfillment {
    Document {
        part_id: String,
        document_type: String,
        count: u32,
        shared: bool,
        when: Option<Condition>,
        evidence_refs: Vec<EvidenceRef>,
    },
    Translation {
        part_id: String,
        count: u32,
        shared: bool,
        when: Option<Condition>,
        evidence_refs: Vec<EvidenceRef>,
    },
    AllOf {
        parts: Vec<Fulfillment>,
    },
    OneOf {
        parts: Vec<Fulfillment>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OfficialSubmission {
    pub notes: KnownOrUnknown<Vec<String>>,
    pub upload_slot: UploadSlot,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnownOrUnknown<T> {
    Unknown,
    Known { value: T },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum UploadSlot {
    Unknown,
    CaseSpecificChecklist,
    Fixed { value: String },
    NotApplicable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceRef {
    pub revision_id: String,
    pub unit_id: String,
    pub source_snapshot_date: NaiveDate,
    pub source_sha256: String,
    pub authority_tier: AuthorityTier,
    pub scope: EvidenceScope,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityTier {
    PrimarySource,
    DelegatedSource,
    SecondarySource,
    Unknown,
}

/// Scope where this exact evidence unit applies. Empty jurisdiction/locale
/// arrays mean the source binding is not geographically or linguistically
/// constrained; pathway and stage coverage are always explicit.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceScope {
    pub family_id: String,
    pub pathway_ids: Vec<String>,
    pub stages: Vec<String>,
    pub jurisdictions: Vec<String>,
    pub locales: Vec<String>,
}

/// A deliberately small, typed condition AST.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    Eq {
        path: String,
        value: FactValue,
        evidence_refs: Vec<EvidenceRef>,
    },
    In {
        path: String,
        values: Vec<FactValue>,
        evidence_refs: Vec<EvidenceRef>,
    },
    All {
        terms: Vec<Condition>,
        evidence_refs: Vec<EvidenceRef>,
    },
    Any {
        terms: Vec<Condition>,
        evidence_refs: Vec<EvidenceRef>,
    },
    Not {
        term: Box<Condition>,
        evidence_refs: Vec<EvidenceRef>,
    },
}

/// Literal value types supported by the evaluator. Numbers are safe integers;
/// dates are ISO calendar dates, not durations or timestamps.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum FactValue {
    Boolean(bool),
    Integer(i64),
    String(String),
    Date(NaiveDate),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FactsCompleteness {
    Complete,
    Incomplete,
}

/// Caller-owned, local facts. Missing keys and explicit `Unknown` values never
/// become false. Extra facts not declared by the selected list are ignored.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFacts {
    pub completeness: FactsCompleteness,
    pub case_facts: BTreeMap<String, FactState>,
    pub repeat_axes: BTreeMap<String, RepeatedFactSet>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum FactState {
    Known { value: FactValue },
    Unknown { reason: UnknownFactReason },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnknownFactReason {
    NotProvided,
    NotConfirmed,
    IncompleteSource,
    Unsupported,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepeatedFactSet {
    /// `false` means this set may omit additional local instances.
    pub complete: bool,
    pub instances: Vec<FactInstance>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FactInstance {
    pub local_subject_id: Option<String>,
    pub local_subject_role: Option<String>,
    pub occurrence_key: String,
    pub facts: BTreeMap<String, FactState>,
}

/// Evaluation context is explicit and has no implicit current-date/path default.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationContext {
    pub as_of: NaiveDate,
    pub pathway_id: String,
    pub stage: String,
    pub jurisdiction: Option<String>,
    pub locale: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TruthValue {
    True,
    False,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeStatus {
    Complete,
    Partial,
    Unknown,
    ContextIncomplete,
    OutOfScope,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementStatus {
    Required,
    NotApplicable,
    ConditionalUnresolved,
    Optional,
    OnRequest,
    ScopeIncomplete,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequirementEvaluation {
    pub requirement_id: String,
    /// A length-prefixed, stable local key. `None` is used for an unexpanded
    /// remainder where a complete occurrence key does not exist.
    pub instance_key: Option<String>,
    pub subject: SubjectApplicability,
    pub subject_applicability: TruthValue,
    pub local_subject_role: Option<String>,
    pub condition: TruthValue,
    pub exceptions: Vec<ExceptionEvaluation>,
    pub fulfillment: FulfillmentEvaluation,
    pub unknown_facts: Vec<String>,
    pub status: RequirementStatus,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExceptionEvaluation {
    pub exception_id: String,
    pub condition: TruthValue,
    pub effect: ExceptionEffect,
    pub unknown_facts: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum FulfillmentEvaluation {
    Document {
        part_id: String,
        count: u32,
        shared: bool,
        applicability: TruthValue,
        unknown_facts: Vec<String>,
    },
    Translation {
        part_id: String,
        count: u32,
        shared: bool,
        applicability: TruthValue,
        unknown_facts: Vec<String>,
    },
    AllOf {
        applicability: TruthValue,
        parts: Vec<FulfillmentEvaluation>,
        unknown_facts: Vec<String>,
    },
    OneOf {
        applicability: TruthValue,
        parts: Vec<FulfillmentEvaluation>,
        unknown_facts: Vec<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvaluationReport {
    pub schema: String,
    pub document_list_id: String,
    pub document_list_sha256: String,
    pub context: EvaluationContext,
    pub scope_status: ScopeStatus,
    pub facts_completeness: FactsCompleteness,
    pub requirements: Vec<RequirementEvaluation>,
    pub result_sha256: String,
}

impl EvaluationReport {
    /// Canonical JCS bytes for the complete report, including `result_sha256`.
    pub fn canonical_json_bytes(&self) -> Result<Vec<u8>, ValidationError> {
        let value = serde_json::to_value(self)
            .map_err(|error| ValidationError::CanonicalEncoding(error.to_string()))?;
        canonical_json(&value)
    }
}

/// A validated payload with its exact canonical bytes and content digest.
#[derive(Clone, Debug)]
pub struct ValidatedDocumentList {
    payload: DocumentRequirementsPayload,
    canonical_payload: Vec<u8>,
    payload_sha256: String,
}

impl ValidatedDocumentList {
    pub fn payload(&self) -> &DocumentRequirementsPayload {
        &self.payload
    }

    pub fn canonical_payload_bytes(&self) -> &[u8] {
        &self.canonical_payload
    }

    pub fn payload_sha256(&self) -> &str {
        &self.payload_sha256
    }
}

/// Validate bounded JSON bytes and calculate the canonical payload digest.
pub fn validate(bytes: &[u8]) -> Result<ValidatedDocumentList, ValidationError> {
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Err(ValidationError::PayloadTooLarge);
    }
    let value = parse_strict_json(bytes)?;
    let payload: DocumentRequirementsPayload = serde_json::from_value(value)
        .map_err(|error| ValidationError::InvalidPayload(error.to_string()))?;
    validate_payload(&payload)?;
    let normalized = serde_json::to_value(&payload)
        .map_err(|error| ValidationError::CanonicalEncoding(error.to_string()))?;
    let canonical_payload = canonical_json(&normalized)?;
    let payload_sha256 = digest_hex(PAYLOAD_HASH_PREFIX, &canonical_payload);
    Ok(ValidatedDocumentList {
        payload,
        canonical_payload,
        payload_sha256,
    })
}

/// Evaluate a validated document list against local facts and an explicit context.
pub fn evaluate(
    rules: &ValidatedDocumentList,
    local_facts: &LocalFacts,
    context: &EvaluationContext,
) -> Result<EvaluationReport, EvaluationError> {
    validate_context(context)?;
    validate_local_facts(rules.payload(), local_facts)?;

    let scope_status = determine_scope(&rules.payload.scope, context);
    let estimated_rows = estimate_result_rows(&rules.payload, local_facts, scope_status)?;
    if estimated_rows > MAX_EVALUATION_ROWS {
        return Err(EvaluationError::TooManyEvaluationResults);
    }
    let work_units = estimate_evaluation_work(&rules.payload, local_facts, scope_status)?;
    if work_units > MAX_EVALUATION_WORK_UNITS {
        return Err(EvaluationError::EvaluationWorkLimit);
    }
    let definitions: BTreeMap<&str, &FactDefinition> = rules
        .payload
        .inputs
        .iter()
        .map(|definition| (definition.path.as_str(), definition))
        .collect();
    let mut results = Vec::with_capacity(estimated_rows);

    for rule in &rules.payload.requirements {
        if matches!(
            scope_status,
            ScopeStatus::OutOfScope | ScopeStatus::ContextIncomplete
        ) {
            push_evaluation_result(&mut results, scope_incomplete_result(rule, "scope.context"))?;
            continue;
        }
        if rule.repeat.is_none()
            && matches!(
                rule.subject.scope,
                SubjectScope::Person | SubjectScope::Organization
            )
        {
            push_evaluation_result(
                &mut results,
                scope_incomplete_result(rule, "subject.instances"),
            )?;
            continue;
        }

        match &rule.repeat {
            None => {
                let evaluated =
                    evaluate_rule_instance(rule, None, &local_facts.case_facts, None, &definitions);
                push_evaluation_result(&mut results, evaluated)?;
            }
            Some(repeat) => match local_facts.repeat_axes.get(&repeat.axis_id) {
                None => {
                    push_evaluation_result(&mut results, unexpanded_result(rule, &repeat.axis_id))?
                }
                Some(set) => {
                    let mut instances: Vec<&FactInstance> = set.instances.iter().collect();
                    instances.sort_by(|left, right| {
                        (
                            &left.occurrence_key,
                            &left.local_subject_id,
                            &left.local_subject_role,
                        )
                            .cmp(&(
                                &right.occurrence_key,
                                &right.local_subject_id,
                                &right.local_subject_role,
                            ))
                    });
                    for instance in instances {
                        push_evaluation_result(
                            &mut results,
                            evaluate_rule_instance(
                                rule,
                                Some(instance),
                                &local_facts.case_facts,
                                Some(&instance.facts),
                                &definitions,
                            ),
                        )?;
                    }
                    if !set.complete {
                        push_evaluation_result(
                            &mut results,
                            unexpanded_result(rule, &repeat.axis_id),
                        )?;
                    }
                }
            },
        }
    }

    let mut report = EvaluationReport {
        schema: EVALUATION_REPORT_SCHEMA.to_owned(),
        document_list_id: rules.payload.document_list_id.clone(),
        document_list_sha256: rules.payload_sha256.clone(),
        context: context.clone(),
        scope_status,
        facts_completeness: local_facts.completeness,
        requirements: results,
        result_sha256: String::new(),
    };
    report.result_sha256 = report_digest(&report)?;
    Ok(report)
}

fn push_evaluation_result(
    results: &mut Vec<RequirementEvaluation>,
    result: RequirementEvaluation,
) -> Result<(), EvaluationError> {
    if results.len() >= MAX_EVALUATION_ROWS {
        return Err(EvaluationError::TooManyEvaluationResults);
    }
    results.push(result);
    Ok(())
}

fn estimate_result_rows(
    payload: &DocumentRequirementsPayload,
    facts: &LocalFacts,
    scope_status: ScopeStatus,
) -> Result<usize, EvaluationError> {
    let mut rows = 0usize;
    for rule in &payload.requirements {
        let rule_rows = if matches!(
            scope_status,
            ScopeStatus::OutOfScope | ScopeStatus::ContextIncomplete
        ) {
            1
        } else if let Some(repeat) = &rule.repeat {
            match facts.repeat_axes.get(&repeat.axis_id) {
                None => 1,
                Some(set) => set
                    .instances
                    .len()
                    .saturating_add(if set.complete { 0 } else { 1 }),
            }
        } else {
            1
        };
        rows = rows.saturating_add(rule_rows);
        if rows > MAX_EVALUATION_ROWS {
            return Err(EvaluationError::TooManyEvaluationResults);
        }
    }
    Ok(rows)
}

fn estimate_evaluation_work(
    payload: &DocumentRequirementsPayload,
    facts: &LocalFacts,
    scope_status: ScopeStatus,
) -> Result<usize, EvaluationError> {
    let mut work = 0usize;
    for rule in &payload.requirements {
        let rows = if matches!(
            scope_status,
            ScopeStatus::OutOfScope | ScopeStatus::ContextIncomplete
        ) {
            1
        } else if let Some(repeat) = &rule.repeat {
            match facts.repeat_axes.get(&repeat.axis_id) {
                None => 1,
                Some(set) => set
                    .instances
                    .len()
                    .saturating_add(if set.complete { 0 } else { 1 }),
            }
        } else {
            1
        };
        let mut per_row = 1usize;
        if let Some(condition) = &rule.when {
            per_row = per_row.saturating_add(condition_node_count(condition));
        }
        for exception in &rule.exceptions {
            per_row = per_row
                .saturating_add(1)
                .saturating_add(condition_node_count(&exception.when));
        }
        per_row = per_row.saturating_add(fulfillment_node_count(&rule.fulfillment));
        per_row = per_row.saturating_add(fulfillment_condition_node_count(&rule.fulfillment));
        work = work.saturating_add(rows.saturating_mul(per_row));
        if work > MAX_EVALUATION_WORK_UNITS {
            return Err(EvaluationError::EvaluationWorkLimit);
        }
    }
    Ok(work)
}

fn condition_node_count(condition: &Condition) -> usize {
    match condition {
        Condition::Eq { .. } | Condition::In { .. } => 1,
        Condition::Not { term, .. } => 1usize.saturating_add(condition_node_count(term)),
        Condition::All { terms, .. } | Condition::Any { terms, .. } => 1usize.saturating_add(
            terms
                .iter()
                .map(condition_node_count)
                .fold(0usize, usize::saturating_add),
        ),
    }
}

fn fulfillment_node_count(fulfillment: &Fulfillment) -> usize {
    match fulfillment {
        Fulfillment::Document { .. } | Fulfillment::Translation { .. } => 1,
        Fulfillment::AllOf { parts } | Fulfillment::OneOf { parts } => 1usize.saturating_add(
            parts
                .iter()
                .map(fulfillment_node_count)
                .fold(0usize, usize::saturating_add),
        ),
    }
}

fn fulfillment_condition_node_count(fulfillment: &Fulfillment) -> usize {
    match fulfillment {
        Fulfillment::Document { when, .. } | Fulfillment::Translation { when, .. } => {
            when.as_ref().map_or(0, condition_node_count)
        }
        Fulfillment::AllOf { parts } | Fulfillment::OneOf { parts } => parts
            .iter()
            .map(fulfillment_condition_node_count)
            .fold(0usize, usize::saturating_add),
    }
}

#[derive(Debug, Error)]
pub enum EvaluationError {
    #[error("evaluation context contains an invalid pathway or stage identifier")]
    InvalidContext,
    #[error("local facts exceed the configured entry limit")]
    TooManyFacts,
    #[error("local fact data contains an invalid key or value")]
    InvalidFactData,
    #[error("known local fact has a value type that conflicts with the list declaration")]
    FactTypeMismatch,
    #[error("local repeat axes exceed the configured limit")]
    TooManyRepeatAxes,
    #[error("local repeat instances exceed the configured limit")]
    TooManyRepeatInstances,
    #[error("evaluation report would exceed the configured row limit")]
    TooManyEvaluationResults,
    #[error("evaluation work would exceed the configured limit")]
    EvaluationWorkLimit,
    #[error("evaluation report could not be serialized: {0}")]
    Serialization(String),
}

fn validate_payload(payload: &DocumentRequirementsPayload) -> Result<(), ValidationError> {
    if payload.schema != DOCUMENT_REQUIREMENTS_SCHEMA {
        return Err(ValidationError::InvalidPayload(
            "unsupported schema identifier".into(),
        ));
    }
    validate_identifier(&payload.document_list_id, "document_list_id")?;
    if payload.scope.pathway_ids.is_empty() || payload.scope.stages.is_empty() {
        return invalid("scope pathway_ids and stages must be non-empty");
    }
    validate_identifier(&payload.scope.family_id, "scope.family_id")?;
    validate_unique_identifiers(&payload.scope.pathway_ids, "scope.pathway_ids")?;
    validate_unique_identifiers(&payload.scope.stages, "scope.stages")?;
    validate_unique_identifiers(&payload.scope.jurisdictions, "scope.jurisdictions")?;
    validate_unique_identifiers(&payload.scope.locales, "scope.locales")?;
    if let (Some(from), Some(until)) = (payload.scope.effective_from, payload.scope.effective_until)
    {
        if from > until {
            return invalid("scope effective_from must not be after effective_until");
        }
    }
    if payload.inputs.len() > MAX_INPUTS {
        return Err(ValidationError::TooManyJsonEntries);
    }
    if payload.requirements.len() > MAX_REQUIREMENTS {
        return Err(ValidationError::TooManyJsonEntries);
    }

    let mut definitions = BTreeMap::new();
    for definition in &payload.inputs {
        validate_fact_path(&definition.path)?;
        if definitions
            .insert(definition.path.as_str(), definition)
            .is_some()
        {
            return invalid("input fact paths must be unique");
        }
        if let InputScope::Occurrence { axis_id } = &definition.scope {
            validate_identifier(axis_id, "input scope axis_id")?;
        }
    }

    let mut requirement_ids = BTreeSet::new();
    for rule in &payload.requirements {
        validate_identifier(&rule.requirement_id, "requirement_id")?;
        validate_identifier(&rule.document_type, "document_type")?;
        validate_nonempty_string(&rule.label, "label", 512)?;
        if !requirement_ids.insert(rule.requirement_id.as_str()) {
            return invalid("requirement_id values must be unique");
        }
        validate_subject_applicability(&rule.subject)?;
        if rule.requirement_class == RequirementClass::Conditional && rule.when.is_none() {
            return invalid("conditional requirements must declare a condition");
        }
        if rule.evidence_refs.is_empty() || rule.evidence_refs.len() > MAX_EVIDENCE_REFS {
            return invalid("each requirement must have 1 to 256 evidence_refs");
        }
        validate_evidence_refs(&rule.evidence_refs, "requirement.evidence_refs")?;
        if let Some(repeat) = &rule.repeat {
            validate_identifier(&repeat.axis_id, "repeat.axis_id")?;
        }
        if let Some(condition) = &rule.when {
            let mut budget = 0;
            validate_condition(
                condition,
                rule.repeat.as_ref(),
                &definitions,
                0,
                &mut budget,
            )?;
        }
        let mut exception_ids = BTreeSet::new();
        for exception in &rule.exceptions {
            validate_identifier(&exception.exception_id, "exception_id")?;
            if !exception_ids.insert(exception.exception_id.as_str()) {
                return invalid("exception_id values must be unique per requirement");
            }
            validate_evidence_refs(&exception.evidence_refs, "exception.evidence_refs")?;
            let mut budget = 0;
            validate_condition(
                &exception.when,
                rule.repeat.as_ref(),
                &definitions,
                0,
                &mut budget,
            )?;
        }
        let mut part_ids = BTreeSet::new();
        let mut fulfillment_budget = 0;
        validate_fulfillment(
            &rule.fulfillment,
            rule.repeat.as_ref(),
            &definitions,
            0,
            &mut fulfillment_budget,
            &mut part_ids,
        )?;
        validate_submission(&rule.official_submission)?;
    }
    Ok(())
}

fn validate_condition(
    condition: &Condition,
    repeat: Option<&RepeatAxis>,
    definitions: &BTreeMap<&str, &FactDefinition>,
    depth: usize,
    budget: &mut usize,
) -> Result<(), ValidationError> {
    if depth > MAX_CONDITION_DEPTH {
        return invalid("condition exceeds the nesting limit");
    }
    *budget += 1;
    if *budget > MAX_CONDITION_NODES {
        return invalid("condition exceeds the node limit");
    }
    let evidence_refs = match condition {
        Condition::Eq { evidence_refs, .. }
        | Condition::In { evidence_refs, .. }
        | Condition::All { evidence_refs, .. }
        | Condition::Any { evidence_refs, .. }
        | Condition::Not { evidence_refs, .. } => evidence_refs,
    };
    validate_evidence_refs(evidence_refs, "condition.evidence_refs")?;
    match condition {
        Condition::Eq { path, value, .. } => {
            let definition = condition_definition(path, repeat, definitions)?;
            validate_literal(value)?;
            if fact_type_for_value(value) != definition.value_type {
                return invalid("condition literal type conflicts with its input declaration");
            }
        }
        Condition::In { path, values, .. } => {
            let definition = condition_definition(path, repeat, definitions)?;
            if values.is_empty() {
                return invalid("in condition values must be non-empty");
            }
            if values.len() > MAX_CONTAINER_ITEMS {
                return Err(ValidationError::TooManyJsonEntries);
            }
            let mut unique = BTreeSet::new();
            for value in values {
                validate_literal(value)?;
                if fact_type_for_value(value) != definition.value_type {
                    return invalid("condition literal type conflicts with its input declaration");
                }
                let encoded = serde_json::to_vec(value)
                    .map_err(|error| ValidationError::CanonicalEncoding(error.to_string()))?;
                if !unique.insert(encoded) {
                    return invalid("in condition values must be unique");
                }
            }
        }
        Condition::All { terms, .. } | Condition::Any { terms, .. } => {
            if terms.is_empty() {
                return invalid("all/any conditions must contain at least one term");
            }
            for term in terms {
                validate_condition(term, repeat, definitions, depth + 1, budget)?;
            }
        }
        Condition::Not { term, .. } => {
            validate_condition(term, repeat, definitions, depth + 1, budget)?;
        }
    }
    Ok(())
}

fn validate_subject_applicability(subject: &SubjectApplicability) -> Result<(), ValidationError> {
    match subject.scope {
        SubjectScope::Case if !subject.roles.is_empty() => {
            invalid("case-scoped requirements must not declare subject roles")
        }
        SubjectScope::Person | SubjectScope::Organization if subject.roles.is_empty() => {
            invalid("person- and organization-scoped requirements must declare roles")
        }
        _ => validate_unique_identifiers(&subject.roles, "subject.roles"),
    }
}

fn validate_evidence_refs(refs: &[EvidenceRef], field: &str) -> Result<(), ValidationError> {
    if refs.is_empty() || refs.len() > MAX_EVIDENCE_REFS {
        return invalid(format!(
            "{field} must contain 1 to {MAX_EVIDENCE_REFS} references"
        ));
    }
    let mut seen = BTreeSet::new();
    for evidence in refs {
        validate_identifier(&evidence.revision_id, "evidence revision_id")?;
        validate_identifier(&evidence.unit_id, "evidence unit_id")?;
        if !is_sha256_hex(&evidence.source_sha256) {
            return invalid("evidence source_sha256 must be 64 lowercase hexadecimal characters");
        }
        validate_identifier(&evidence.scope.family_id, "evidence scope family_id")?;
        if evidence.scope.pathway_ids.is_empty() || evidence.scope.stages.is_empty() {
            return invalid("evidence scope pathway_ids and stages must be non-empty");
        }
        validate_unique_identifiers(&evidence.scope.pathway_ids, "evidence scope pathway_ids")?;
        validate_unique_identifiers(&evidence.scope.stages, "evidence scope stages")?;
        validate_unique_identifiers(
            &evidence.scope.jurisdictions,
            "evidence scope jurisdictions",
        )?;
        validate_unique_identifiers(&evidence.scope.locales, "evidence scope locales")?;
        if !seen.insert((&evidence.revision_id, &evidence.unit_id)) {
            return invalid(format!("{field} must contain unique references"));
        }
    }
    Ok(())
}

fn validate_fulfillment(
    fulfillment: &Fulfillment,
    repeat: Option<&RepeatAxis>,
    definitions: &BTreeMap<&str, &FactDefinition>,
    depth: usize,
    budget: &mut usize,
    part_ids: &mut BTreeSet<String>,
) -> Result<(), ValidationError> {
    if depth > MAX_FULFILLMENT_DEPTH {
        return invalid("fulfillment exceeds the nesting limit");
    }
    *budget += 1;
    if *budget > MAX_FULFILLMENT_NODES {
        return invalid("fulfillment exceeds the node limit");
    }
    match fulfillment {
        Fulfillment::Document {
            part_id,
            document_type,
            count,
            when,
            evidence_refs,
            ..
        } => {
            validate_fulfillment_part(part_id, *count, evidence_refs, part_ids)?;
            validate_identifier(document_type, "fulfillment document_type")?;
            if let Some(condition) = when {
                let mut condition_budget = 0;
                validate_condition(condition, repeat, definitions, 0, &mut condition_budget)?;
            }
        }
        Fulfillment::Translation {
            part_id,
            count,
            when,
            evidence_refs,
            ..
        } => {
            validate_fulfillment_part(part_id, *count, evidence_refs, part_ids)?;
            if let Some(condition) = when {
                let mut condition_budget = 0;
                validate_condition(condition, repeat, definitions, 0, &mut condition_budget)?;
            }
        }
        Fulfillment::AllOf { parts } => {
            if parts.is_empty() {
                return invalid("all_of fulfillment must contain a part");
            }
            for part in parts {
                validate_fulfillment(part, repeat, definitions, depth + 1, budget, part_ids)?;
            }
        }
        Fulfillment::OneOf { parts } => {
            if parts.len() < 2 {
                return invalid("one_of fulfillment must contain at least two alternatives");
            }
            for part in parts {
                validate_fulfillment(part, repeat, definitions, depth + 1, budget, part_ids)?;
            }
        }
    }
    Ok(())
}

fn validate_fulfillment_part(
    part_id: &str,
    count: u32,
    evidence_refs: &[EvidenceRef],
    part_ids: &mut BTreeSet<String>,
) -> Result<(), ValidationError> {
    validate_identifier(part_id, "fulfillment part_id")?;
    if count == 0 || count > MAX_FULFILLMENT_COUNT {
        return invalid("fulfillment count must be between 1 and 10,000");
    }
    if !part_ids.insert(part_id.to_owned()) {
        return invalid("fulfillment part_id values must be unique per requirement");
    }
    validate_evidence_refs(evidence_refs, "fulfillment.evidence_refs")
}

fn validate_submission(submission: &OfficialSubmission) -> Result<(), ValidationError> {
    if let KnownOrUnknown::Known { value } = &submission.notes {
        if value.len() > MAX_CONTAINER_ITEMS {
            return Err(ValidationError::TooManyJsonEntries);
        }
        for note in value {
            validate_nonempty_string(note, "official_submission note", 4_096)?;
        }
    }
    if let UploadSlot::Fixed { value } = &submission.upload_slot {
        validate_nonempty_string(value, "official_submission upload_slot", 256)?;
    }
    Ok(())
}

fn condition_definition<'a>(
    path: &str,
    repeat: Option<&RepeatAxis>,
    definitions: &'a BTreeMap<&str, &'a FactDefinition>,
) -> Result<&'a FactDefinition, ValidationError> {
    validate_fact_path(path)?;
    let definition = definitions.get(path).copied().ok_or_else(|| {
        ValidationError::InvalidPayload("condition references an undeclared input".into())
    })?;
    match (&definition.scope, repeat) {
        (InputScope::Case, _) => {}
        (InputScope::Occurrence { axis_id }, Some(repeat)) if axis_id == &repeat.axis_id => {}
        (InputScope::Occurrence { .. }, _) => {
            return invalid("occurrence-scoped inputs require a matching repeat axis")
        }
    }
    Ok(definition)
}

fn validate_literal(value: &FactValue) -> Result<(), ValidationError> {
    match value {
        FactValue::Integer(value) if value.unsigned_abs() > MAX_SAFE_INTEGER as u64 => {
            invalid("integer literal is outside the interoperable safe range")
        }
        FactValue::String(value) => {
            validate_nonempty_string(value, "string literal", MAX_STRING_BYTES)
        }
        _ => Ok(()),
    }
}

fn validate_context(context: &EvaluationContext) -> Result<(), EvaluationError> {
    if !is_identifier(&context.pathway_id)
        || !is_identifier(&context.stage)
        || context
            .jurisdiction
            .as_ref()
            .is_some_and(|value| !is_identifier(value))
        || context
            .locale
            .as_ref()
            .is_some_and(|value| !is_identifier(value))
    {
        return Err(EvaluationError::InvalidContext);
    }
    Ok(())
}

fn validate_local_facts(
    payload: &DocumentRequirementsPayload,
    facts: &LocalFacts,
) -> Result<(), EvaluationError> {
    if facts.repeat_axes.len() > MAX_REPEAT_AXES {
        return Err(EvaluationError::TooManyRepeatAxes);
    }
    let mut count = facts.case_facts.len();
    let mut occurrences = 0usize;
    for set in facts.repeat_axes.values() {
        occurrences = occurrences.saturating_add(set.instances.len());
        count = count.saturating_add(set.instances.len());
        for instance in &set.instances {
            count = count.saturating_add(instance.facts.len());
        }
    }
    if count > MAX_FACTS {
        return Err(EvaluationError::TooManyFacts);
    }
    if occurrences > MAX_REPEAT_INSTANCES {
        return Err(EvaluationError::TooManyRepeatInstances);
    }

    let definitions: BTreeMap<&str, &FactDefinition> = payload
        .inputs
        .iter()
        .map(|definition| (definition.path.as_str(), definition))
        .collect();
    for (path, state) in &facts.case_facts {
        if !is_fact_path(path) {
            return Err(EvaluationError::InvalidFactData);
        }
        if let (Some(definition), FactState::Known { value }) =
            (definitions.get(path.as_str()), state)
        {
            if !matches!(definition.scope, InputScope::Case)
                || fact_type_for_value(value) != definition.value_type
                || !runtime_literal_is_valid(value)
            {
                return Err(EvaluationError::FactTypeMismatch);
            }
        }
    }
    for (axis_id, set) in &facts.repeat_axes {
        if !is_identifier(axis_id) || set.instances.len() > MAX_REPEAT_INSTANCES {
            return Err(EvaluationError::InvalidFactData);
        }
        let mut occurrence_keys = BTreeSet::new();
        for instance in &set.instances {
            if !is_local_key(&instance.occurrence_key)
                || instance
                    .local_subject_id
                    .as_ref()
                    .is_some_and(|value| !is_local_key(value))
                || instance
                    .local_subject_role
                    .as_ref()
                    .is_some_and(|value| !is_identifier(value))
                || !occurrence_keys.insert((
                    instance.local_subject_id.as_deref(),
                    instance.occurrence_key.as_str(),
                ))
            {
                return Err(EvaluationError::InvalidFactData);
            }
            for (path, state) in &instance.facts {
                if !is_fact_path(path) {
                    return Err(EvaluationError::InvalidFactData);
                }
                if let (Some(definition), FactState::Known { value }) =
                    (definitions.get(path.as_str()), state)
                {
                    if !matches!(&definition.scope, InputScope::Occurrence { axis_id: declared } if declared == axis_id)
                        || fact_type_for_value(value) != definition.value_type
                        || !runtime_literal_is_valid(value)
                    {
                        return Err(EvaluationError::FactTypeMismatch);
                    }
                }
            }
        }
    }
    Ok(())
}

fn evaluate_rule_instance(
    rule: &RequirementRule,
    instance: Option<&FactInstance>,
    case_facts: &BTreeMap<String, FactState>,
    occurrence_facts: Option<&BTreeMap<String, FactState>>,
    definitions: &BTreeMap<&str, &FactDefinition>,
) -> RequirementEvaluation {
    let subject_unknown_fact = match (&rule.subject.scope, instance) {
        (SubjectScope::Person | SubjectScope::Organization, Some(item))
            if item.local_subject_id.is_none() =>
        {
            Some("subject.identity")
        }
        (SubjectScope::Person | SubjectScope::Organization, Some(item))
            if item.local_subject_role.is_none() =>
        {
            Some("subject.role")
        }
        _ => None,
    };
    let subject_applicability = match (&rule.subject.scope, instance) {
        (SubjectScope::Case, _) | (_, None) => TruthValue::True,
        (SubjectScope::Person | SubjectScope::Organization, Some(item)) => {
            if subject_unknown_fact.is_some() {
                TruthValue::Unknown
            } else if item
                .local_subject_role
                .as_deref()
                .is_some_and(|role| rule.subject.roles.iter().any(|allowed| allowed == role))
            {
                TruthValue::True
            } else {
                TruthValue::False
            }
        }
    };
    let condition = match subject_applicability {
        TruthValue::False => ConditionResult::false_value(),
        TruthValue::Unknown => {
            ConditionResult::unknown(subject_unknown_fact.unwrap_or("subject.role"))
        }
        TruthValue::True => rule
            .when
            .as_ref()
            .map(|condition| {
                evaluate_condition(condition, case_facts, occurrence_facts, definitions)
            })
            .unwrap_or_else(ConditionResult::true_value),
    };
    let exceptions = rule
        .exceptions
        .iter()
        .map(|exception| {
            let evaluated = if subject_applicability == TruthValue::True {
                evaluate_condition(&exception.when, case_facts, occurrence_facts, definitions)
            } else {
                ConditionResult {
                    truth: subject_applicability,
                    unknown_facts: if subject_applicability == TruthValue::Unknown {
                        vec![subject_unknown_fact.unwrap_or("subject.role").to_owned()]
                    } else {
                        Vec::new()
                    },
                }
            };
            ExceptionEvaluation {
                exception_id: exception.exception_id.clone(),
                condition: evaluated.truth,
                effect: exception.effect,
                unknown_facts: evaluated.unknown_facts,
            }
        })
        .collect::<Vec<_>>();
    let exception_truths = exceptions
        .iter()
        .map(|item| item.condition)
        .collect::<Vec<_>>();
    let effective_applicability = requirement_applicability(condition.truth, &exception_truths);
    let fulfillment = evaluate_fulfillment(
        &rule.fulfillment,
        case_facts,
        occurrence_facts,
        definitions,
        effective_applicability,
    );
    let mut unknown_facts = BTreeSet::new();
    unknown_facts.extend(condition.unknown_facts.iter().cloned());
    for exception in &exceptions {
        unknown_facts.extend(exception.unknown_facts.iter().cloned());
    }
    unknown_facts.extend(fulfillment_unknown_facts(&fulfillment));
    let status = requirement_status_with_exceptions(
        rule.requirement_class,
        condition.truth,
        &exception_truths,
    );
    RequirementEvaluation {
        requirement_id: rule.requirement_id.clone(),
        instance_key: instance.and_then(|item| {
            if matches!(
                rule.subject.scope,
                SubjectScope::Person | SubjectScope::Organization
            ) && item.local_subject_id.is_none()
            {
                None
            } else {
                Some(make_instance_key(
                    &rule.requirement_id,
                    item.local_subject_id.as_deref(),
                    &item.occurrence_key,
                ))
            }
        }),
        subject: rule.subject.clone(),
        subject_applicability,
        local_subject_role: instance.and_then(|item| item.local_subject_role.clone()),
        condition: condition.truth,
        exceptions,
        fulfillment,
        unknown_facts: unknown_facts.into_iter().collect(),
        status,
    }
}

struct ConditionResult {
    truth: TruthValue,
    unknown_facts: Vec<String>,
}

impl ConditionResult {
    fn true_value() -> Self {
        Self {
            truth: TruthValue::True,
            unknown_facts: Vec::new(),
        }
    }

    fn false_value() -> Self {
        Self {
            truth: TruthValue::False,
            unknown_facts: Vec::new(),
        }
    }

    fn unknown(path: &str) -> Self {
        Self {
            truth: TruthValue::Unknown,
            unknown_facts: vec![path.to_owned()],
        }
    }
}

fn evaluate_condition(
    condition: &Condition,
    case_facts: &BTreeMap<String, FactState>,
    occurrence_facts: Option<&BTreeMap<String, FactState>>,
    definitions: &BTreeMap<&str, &FactDefinition>,
) -> ConditionResult {
    match condition {
        Condition::Eq { path, value, .. } => compare_fact(
            path,
            std::slice::from_ref(value),
            case_facts,
            occurrence_facts,
            definitions,
            false,
        ),
        Condition::In { path, values, .. } => compare_fact(
            path,
            values,
            case_facts,
            occurrence_facts,
            definitions,
            true,
        ),
        Condition::Not { term, .. } => {
            let mut result = evaluate_condition(term, case_facts, occurrence_facts, definitions);
            result.truth = match result.truth {
                TruthValue::True => TruthValue::False,
                TruthValue::False => TruthValue::True,
                TruthValue::Unknown => TruthValue::Unknown,
            };
            result
        }
        Condition::All { terms, .. } => {
            combine_conditions(terms, case_facts, occurrence_facts, definitions, true)
        }
        Condition::Any { terms, .. } => {
            combine_conditions(terms, case_facts, occurrence_facts, definitions, false)
        }
    }
}

fn evaluate_fulfillment(
    fulfillment: &Fulfillment,
    case_facts: &BTreeMap<String, FactState>,
    occurrence_facts: Option<&BTreeMap<String, FactState>>,
    definitions: &BTreeMap<&str, &FactDefinition>,
    parent_applicability: TruthValue,
) -> FulfillmentEvaluation {
    match fulfillment {
        Fulfillment::Document {
            part_id,
            count,
            shared,
            when,
            ..
        } => {
            let result = when
                .as_ref()
                .map(|condition| {
                    evaluate_condition(condition, case_facts, occurrence_facts, definitions)
                })
                .unwrap_or_else(ConditionResult::true_value);
            let applicability = combine_truths([parent_applicability, result.truth], true);
            FulfillmentEvaluation::Document {
                part_id: part_id.clone(),
                count: *count,
                shared: *shared,
                applicability,
                unknown_facts: result.unknown_facts,
            }
        }
        Fulfillment::Translation {
            part_id,
            count,
            shared,
            when,
            ..
        } => {
            let result = when
                .as_ref()
                .map(|condition| {
                    evaluate_condition(condition, case_facts, occurrence_facts, definitions)
                })
                .unwrap_or_else(ConditionResult::true_value);
            let applicability = combine_truths([parent_applicability, result.truth], true);
            FulfillmentEvaluation::Translation {
                part_id: part_id.clone(),
                count: *count,
                shared: *shared,
                applicability,
                unknown_facts: result.unknown_facts,
            }
        }
        Fulfillment::AllOf { parts } => {
            let evaluated = parts
                .iter()
                .map(|part| {
                    evaluate_fulfillment(
                        part,
                        case_facts,
                        occurrence_facts,
                        definitions,
                        parent_applicability,
                    )
                })
                .collect::<Vec<_>>();
            let unknown_facts = fulfillment_unknown_facts_from_evaluations(&evaluated);
            let applicability =
                combine_truths(evaluated.iter().map(fulfillment_applicability), true);
            FulfillmentEvaluation::AllOf {
                applicability,
                parts: evaluated,
                unknown_facts,
            }
        }
        Fulfillment::OneOf { parts } => {
            let evaluated = parts
                .iter()
                .map(|part| {
                    evaluate_fulfillment(
                        part,
                        case_facts,
                        occurrence_facts,
                        definitions,
                        parent_applicability,
                    )
                })
                .collect::<Vec<_>>();
            let unknown_facts = fulfillment_unknown_facts_from_evaluations(&evaluated);
            let applicability =
                combine_truths(evaluated.iter().map(fulfillment_applicability), false);
            FulfillmentEvaluation::OneOf {
                applicability,
                parts: evaluated,
                unknown_facts,
            }
        }
    }
}

fn unknown_fulfillment(
    fulfillment: &Fulfillment,
    truth: TruthValue,
    reason: &str,
) -> FulfillmentEvaluation {
    match fulfillment {
        Fulfillment::Document {
            part_id,
            count,
            shared,
            ..
        } => FulfillmentEvaluation::Document {
            part_id: part_id.clone(),
            count: *count,
            shared: *shared,
            applicability: truth,
            unknown_facts: if truth == TruthValue::Unknown {
                vec![reason.to_owned()]
            } else {
                Vec::new()
            },
        },
        Fulfillment::Translation {
            part_id,
            count,
            shared,
            ..
        } => FulfillmentEvaluation::Translation {
            part_id: part_id.clone(),
            count: *count,
            shared: *shared,
            applicability: truth,
            unknown_facts: if truth == TruthValue::Unknown {
                vec![reason.to_owned()]
            } else {
                Vec::new()
            },
        },
        Fulfillment::AllOf { parts } => {
            let evaluated = parts
                .iter()
                .map(|part| unknown_fulfillment(part, truth, reason))
                .collect::<Vec<_>>();
            FulfillmentEvaluation::AllOf {
                applicability: truth,
                unknown_facts: if truth == TruthValue::Unknown {
                    vec![reason.to_owned()]
                } else {
                    Vec::new()
                },
                parts: evaluated,
            }
        }
        Fulfillment::OneOf { parts } => {
            let evaluated = parts
                .iter()
                .map(|part| unknown_fulfillment(part, truth, reason))
                .collect::<Vec<_>>();
            FulfillmentEvaluation::OneOf {
                applicability: truth,
                unknown_facts: if truth == TruthValue::Unknown {
                    vec![reason.to_owned()]
                } else {
                    Vec::new()
                },
                parts: evaluated,
            }
        }
    }
}

fn fulfillment_applicability(evaluation: &FulfillmentEvaluation) -> TruthValue {
    match evaluation {
        FulfillmentEvaluation::Document { applicability, .. }
        | FulfillmentEvaluation::Translation { applicability, .. }
        | FulfillmentEvaluation::AllOf { applicability, .. }
        | FulfillmentEvaluation::OneOf { applicability, .. } => *applicability,
    }
}

fn fulfillment_unknown_facts(evaluation: &FulfillmentEvaluation) -> Vec<String> {
    let mut facts = BTreeSet::new();
    collect_fulfillment_unknown_facts(evaluation, &mut facts);
    facts.into_iter().collect()
}

fn fulfillment_unknown_facts_from_evaluations(
    evaluations: &[FulfillmentEvaluation],
) -> Vec<String> {
    let mut facts = BTreeSet::new();
    for evaluation in evaluations {
        collect_fulfillment_unknown_facts(evaluation, &mut facts);
    }
    facts.into_iter().collect()
}

fn collect_fulfillment_unknown_facts(
    evaluation: &FulfillmentEvaluation,
    facts: &mut BTreeSet<String>,
) {
    match evaluation {
        FulfillmentEvaluation::Document { unknown_facts, .. }
        | FulfillmentEvaluation::Translation { unknown_facts, .. } => {
            facts.extend(unknown_facts.iter().cloned());
        }
        FulfillmentEvaluation::AllOf {
            parts,
            unknown_facts,
            ..
        }
        | FulfillmentEvaluation::OneOf {
            parts,
            unknown_facts,
            ..
        } => {
            facts.extend(unknown_facts.iter().cloned());
            for part in parts {
                collect_fulfillment_unknown_facts(part, facts);
            }
        }
    }
}

fn combine_truths(values: impl IntoIterator<Item = TruthValue>, is_all: bool) -> TruthValue {
    let mut saw_unknown = false;
    for value in values {
        match (is_all, value) {
            (true, TruthValue::False) => return TruthValue::False,
            (false, TruthValue::True) => return TruthValue::True,
            (_, TruthValue::Unknown) => saw_unknown = true,
            _ => {}
        }
    }
    if saw_unknown {
        TruthValue::Unknown
    } else if is_all {
        TruthValue::True
    } else {
        TruthValue::False
    }
}

fn combine_conditions(
    terms: &[Condition],
    case_facts: &BTreeMap<String, FactState>,
    occurrence_facts: Option<&BTreeMap<String, FactState>>,
    definitions: &BTreeMap<&str, &FactDefinition>,
    is_all: bool,
) -> ConditionResult {
    let mut saw_unknown = false;
    let mut saw_decisive = false;
    let mut unknown_facts = BTreeSet::new();
    for term in terms {
        let result = evaluate_condition(term, case_facts, occurrence_facts, definitions);
        unknown_facts.extend(result.unknown_facts);
        match (is_all, result.truth) {
            (true, TruthValue::False) | (false, TruthValue::True) => saw_decisive = true,
            (_, TruthValue::Unknown) => saw_unknown = true,
            _ => {}
        }
    }
    let truth = if saw_decisive {
        if is_all {
            TruthValue::False
        } else {
            TruthValue::True
        }
    } else if saw_unknown {
        TruthValue::Unknown
    } else if is_all {
        TruthValue::True
    } else {
        TruthValue::False
    };
    ConditionResult {
        truth,
        unknown_facts: unknown_facts.into_iter().collect(),
    }
}

fn compare_fact(
    path: &str,
    expected: &[FactValue],
    case_facts: &BTreeMap<String, FactState>,
    occurrence_facts: Option<&BTreeMap<String, FactState>>,
    definitions: &BTreeMap<&str, &FactDefinition>,
    is_membership: bool,
) -> ConditionResult {
    let definition = definitions.get(path).copied();
    let state = match definition.map(|definition| &definition.scope) {
        Some(InputScope::Occurrence { .. }) => occurrence_facts.and_then(|facts| facts.get(path)),
        _ => case_facts.get(path),
    };
    match state {
        None | Some(FactState::Unknown { .. }) => ConditionResult {
            truth: TruthValue::Unknown,
            unknown_facts: vec![path.to_owned()],
        },
        Some(FactState::Known { value }) => ConditionResult {
            truth: if if is_membership {
                expected.iter().any(|candidate| candidate == value)
            } else {
                expected.first().is_some_and(|candidate| candidate == value)
            } {
                TruthValue::True
            } else {
                TruthValue::False
            },
            unknown_facts: Vec::new(),
        },
    }
}

fn requirement_status_with_exceptions(
    class: RequirementClass,
    condition: TruthValue,
    exceptions: &[TruthValue],
) -> RequirementStatus {
    match requirement_applicability(condition, exceptions) {
        TruthValue::False => RequirementStatus::NotApplicable,
        TruthValue::Unknown => RequirementStatus::ConditionalUnresolved,
        TruthValue::True => match class {
            RequirementClass::Required | RequirementClass::Conditional => {
                RequirementStatus::Required
            }
            RequirementClass::Optional => RequirementStatus::Optional,
            RequirementClass::OnRequest => RequirementStatus::OnRequest,
        },
    }
}

fn requirement_applicability(condition: TruthValue, exceptions: &[TruthValue]) -> TruthValue {
    let exception_applies = combine_truths(exceptions.iter().copied(), false);
    let exception_does_not_apply = match exception_applies {
        TruthValue::True => TruthValue::False,
        TruthValue::False => TruthValue::True,
        TruthValue::Unknown => TruthValue::Unknown,
    };
    combine_truths([condition, exception_does_not_apply], true)
}

fn unexpanded_result(rule: &RequirementRule, axis_id: &str) -> RequirementEvaluation {
    let missing = format!("axis.{axis_id}");
    let exceptions = rule
        .exceptions
        .iter()
        .map(|exception| ExceptionEvaluation {
            exception_id: exception.exception_id.clone(),
            condition: TruthValue::Unknown,
            effect: exception.effect,
            unknown_facts: vec![missing.clone()],
        })
        .collect();
    let fulfillment = unknown_fulfillment(&rule.fulfillment, TruthValue::Unknown, &missing);
    RequirementEvaluation {
        requirement_id: rule.requirement_id.clone(),
        instance_key: None,
        subject: rule.subject.clone(),
        subject_applicability: TruthValue::Unknown,
        local_subject_role: None,
        condition: TruthValue::Unknown,
        exceptions,
        fulfillment,
        unknown_facts: vec![missing],
        status: RequirementStatus::ScopeIncomplete,
    }
}

fn scope_incomplete_result(rule: &RequirementRule, reason: &str) -> RequirementEvaluation {
    let exceptions = rule
        .exceptions
        .iter()
        .map(|exception| ExceptionEvaluation {
            exception_id: exception.exception_id.clone(),
            condition: TruthValue::Unknown,
            effect: exception.effect,
            unknown_facts: vec![reason.to_owned()],
        })
        .collect();
    RequirementEvaluation {
        requirement_id: rule.requirement_id.clone(),
        instance_key: None,
        subject: rule.subject.clone(),
        subject_applicability: TruthValue::Unknown,
        local_subject_role: None,
        condition: TruthValue::Unknown,
        exceptions,
        fulfillment: unknown_fulfillment(&rule.fulfillment, TruthValue::Unknown, reason),
        unknown_facts: vec![reason.to_owned()],
        status: RequirementStatus::ScopeIncomplete,
    }
}

fn make_instance_key(
    requirement_id: &str,
    subject_id: Option<&str>,
    occurrence_key: &str,
) -> String {
    let subject = subject_id.unwrap_or("");
    format!(
        "{}:{}|{}:{}|{}:{}",
        requirement_id.len(),
        requirement_id,
        subject.len(),
        subject,
        occurrence_key.len(),
        occurrence_key
    )
}

fn determine_scope(scope: &ApplicabilityScope, context: &EvaluationContext) -> ScopeStatus {
    if !scope.pathway_ids.iter().any(|id| id == &context.pathway_id)
        || !scope.stages.iter().any(|stage| stage == &context.stage)
        || scope
            .effective_from
            .is_some_and(|from| context.as_of < from)
        || scope
            .effective_until
            .is_some_and(|until| context.as_of > until)
    {
        return ScopeStatus::OutOfScope;
    }
    if (!scope.jurisdictions.is_empty()
        && context
            .jurisdiction
            .as_ref()
            .is_some_and(|value| !scope.jurisdictions.contains(value)))
        || (!scope.locales.is_empty()
            && context
                .locale
                .as_ref()
                .is_some_and(|value| !scope.locales.contains(value)))
    {
        return ScopeStatus::OutOfScope;
    }
    if (!scope.jurisdictions.is_empty() && context.jurisdiction.is_none())
        || (!scope.locales.is_empty() && context.locale.is_none())
    {
        return ScopeStatus::ContextIncomplete;
    }
    match scope.coverage {
        ScopeCoverage::Complete => ScopeStatus::Complete,
        ScopeCoverage::Partial => ScopeStatus::Partial,
        ScopeCoverage::Unknown => ScopeStatus::Unknown,
    }
}

fn report_digest(report: &EvaluationReport) -> Result<String, EvaluationError> {
    #[derive(Serialize)]
    struct HashInput<'a> {
        schema: &'a str,
        document_list_id: &'a str,
        document_list_sha256: &'a str,
        context: &'a EvaluationContext,
        scope_status: ScopeStatus,
        facts_completeness: FactsCompleteness,
        requirements: &'a [RequirementEvaluation],
    }
    let body = HashInput {
        schema: &report.schema,
        document_list_id: &report.document_list_id,
        document_list_sha256: &report.document_list_sha256,
        context: &report.context,
        scope_status: report.scope_status,
        facts_completeness: report.facts_completeness,
        requirements: &report.requirements,
    };
    let value = serde_json::to_value(body)
        .map_err(|error| EvaluationError::Serialization(error.to_string()))?;
    let bytes = canonical_json(&value)
        .map_err(|error| EvaluationError::Serialization(error.to_string()))?;
    Ok(digest_hex(RESULT_HASH_PREFIX, &bytes))
}

fn parse_strict_json(bytes: &[u8]) -> Result<Value, ValidationError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let nodes = Cell::new(0usize);
    let value = StrictJsonSeed {
        depth: 0,
        nodes: &nodes,
    }
    .deserialize(&mut deserializer)
    .map_err(classify_json_error)?;
    deserializer.end().map_err(classify_json_error)?;
    Ok(value)
}

fn classify_json_error(error: serde_json::Error) -> ValidationError {
    let message = error.to_string();
    if message.contains("duplicate JSON object key") {
        ValidationError::DuplicateJsonKey
    } else if message.contains("depth limit") {
        ValidationError::JsonTooDeep
    } else if message.contains("entry limit") {
        ValidationError::TooManyJsonEntries
    } else if message.contains("string limit") {
        ValidationError::StringTooLarge
    } else if message.contains("floating point") || message.contains("safe integer") {
        ValidationError::UnsupportedNumber
    } else {
        ValidationError::InvalidJson(message)
    }
}

struct StrictJsonSeed<'a> {
    depth: usize,
    nodes: &'a Cell<usize>,
}

impl<'a> StrictJsonSeed<'a> {
    fn child(&self) -> Self {
        Self {
            depth: self.depth + 1,
            nodes: self.nodes,
        }
    }

    fn count_node<E: de::Error>(&self) -> Result<(), E> {
        if self.depth > MAX_JSON_DEPTH {
            return Err(E::custom("JSON depth limit exceeded"));
        }
        let next = self.nodes.get().saturating_add(1);
        if next > MAX_JSON_NODES {
            return Err(E::custom("JSON entry limit exceeded"));
        }
        self.nodes.set(next);
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for StrictJsonSeed<'_> {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        self.count_node::<D::Error>()?;
        deserializer.deserialize_any(StrictJsonVisitor { seed: self })
    }
}

struct StrictJsonVisitor<'a> {
    seed: StrictJsonSeed<'a>,
}

impl<'de> Visitor<'de> for StrictJsonVisitor<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a bounded JSON value with unique object keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value.unsigned_abs() > MAX_SAFE_INTEGER as u64 {
            return Err(E::custom("safe integer range exceeded"));
        }
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value > MAX_SAFE_INTEGER as u64 {
            return Err(E::custom("safe integer range exceeded"));
        }
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Err(E::custom("floating point numbers are not supported"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value.len() > MAX_STRING_BYTES {
            return Err(E::custom("string limit exceeded"));
        }
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        if value.len() > MAX_STRING_BYTES {
            return Err(E::custom("string limit exceeded"));
        }
        Ok(Value::String(value))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element_seed(self.seed.child())? {
            if values.len() >= MAX_CONTAINER_ITEMS {
                return Err(de::Error::custom("JSON entry limit exceeded"));
            }
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A>(self, mut object: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut values = Map::new();
        let mut seen = BTreeSet::new();
        while let Some(key) = object.next_key::<String>()? {
            if key.len() > MAX_STRING_BYTES {
                return Err(de::Error::custom("string limit exceeded"));
            }
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom("duplicate JSON object key"));
            }
            if seen.len() > MAX_CONTAINER_ITEMS {
                return Err(de::Error::custom("JSON entry limit exceeded"));
            }
            let value = object.next_value_seed(self.seed.child())?;
            values.insert(key, value);
        }
        Ok(Value::Object(values))
    }
}

fn canonical_json(value: &Value) -> Result<Vec<u8>, ValidationError> {
    let mut output = Vec::new();
    write_canonical_value(value, &mut output)?;
    Ok(output)
}

/// RFC 8785 JSON Canonicalization Scheme for the schema's restricted value set:
/// UTF-8 strings, booleans, null, arrays, objects, and interoperable integers.
fn write_canonical_value(value: &Value, output: &mut Vec<u8>) -> Result<(), ValidationError> {
    match value {
        Value::Null => output.extend_from_slice(b"null"),
        Value::Bool(value) => output.extend_from_slice(if *value { b"true" } else { b"false" }),
        Value::Number(number) => {
            let integer = number
                .as_i64()
                .map(i128::from)
                .or_else(|| number.as_u64().map(i128::from))
                .ok_or(ValidationError::UnsupportedNumber)?;
            if integer.abs() > i128::from(MAX_SAFE_INTEGER) {
                return Err(ValidationError::UnsupportedNumber);
            }
            output.extend_from_slice(integer.to_string().as_bytes());
        }
        Value::String(value) => write_canonical_string(value, output),
        Value::Array(values) => {
            output.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    output.push(b',');
                }
                write_canonical_value(value, output)?;
            }
            output.push(b']');
        }
        Value::Object(values) => {
            let mut entries: Vec<(&str, &Value)> = values
                .iter()
                .map(|(key, value)| (key.as_str(), value))
                .collect();
            entries.sort_by(|left, right| left.0.encode_utf16().cmp(right.0.encode_utf16()));
            output.push(b'{');
            for (index, (key, value)) in entries.iter().enumerate() {
                if index > 0 {
                    output.push(b',');
                }
                write_canonical_string(key, output);
                output.push(b':');
                write_canonical_value(value, output)?;
            }
            output.push(b'}');
        }
    }
    Ok(())
}

fn write_canonical_string(value: &str, output: &mut Vec<u8>) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    output.push(b'"');
    for character in value.chars() {
        match character {
            '"' => output.extend_from_slice(b"\\\""),
            '\\' => output.extend_from_slice(b"\\\\"),
            '\u{0008}' => output.extend_from_slice(b"\\b"),
            '\u{0009}' => output.extend_from_slice(b"\\t"),
            '\u{000a}' => output.extend_from_slice(b"\\n"),
            '\u{000c}' => output.extend_from_slice(b"\\f"),
            '\u{000d}' => output.extend_from_slice(b"\\r"),
            character if (character as u32) < 0x20 => {
                let value = character as u8;
                output.extend_from_slice(b"\\u00");
                output.push(HEX[(value >> 4) as usize]);
                output.push(HEX[(value & 0x0f) as usize]);
            }
            character => {
                let mut encoded = [0; 4];
                output.extend_from_slice(character.encode_utf8(&mut encoded).as_bytes());
            }
        }
    }
    output.push(b'"');
}

fn digest_hex(prefix: &[u8], canonical_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix);
    hasher.update(canonical_bytes);
    let digest = hasher.finalize();
    let mut output = String::with_capacity(64);
    for byte in digest {
        use fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn fact_type_for_value(value: &FactValue) -> FactType {
    match value {
        FactValue::Boolean(_) => FactType::Boolean,
        FactValue::Integer(_) => FactType::Integer,
        FactValue::String(_) => FactType::String,
        FactValue::Date(_) => FactType::Date,
    }
}

fn runtime_literal_is_valid(value: &FactValue) -> bool {
    match value {
        FactValue::Integer(value) => value.unsigned_abs() <= MAX_SAFE_INTEGER as u64,
        FactValue::String(value) => !value.is_empty() && value.len() <= MAX_STRING_BYTES,
        _ => true,
    }
}

fn validate_unique_identifiers(values: &[String], field: &str) -> Result<(), ValidationError> {
    let mut seen = BTreeSet::new();
    for value in values {
        validate_identifier(value, field)?;
        if !seen.insert(value.as_str()) {
            return invalid(format!("{field} values must be unique"));
        }
    }
    if values.len() > MAX_CONTAINER_ITEMS {
        return Err(ValidationError::TooManyJsonEntries);
    }
    Ok(())
}

fn validate_identifier(value: &str, field: &str) -> Result<(), ValidationError> {
    if !is_identifier(value) {
        return invalid(format!("{field} must be a non-empty stable identifier"));
    }
    Ok(())
}

fn validate_fact_path(value: &str) -> Result<(), ValidationError> {
    if !is_fact_path(value) {
        return invalid("fact path must be a non-empty dotted identifier");
    }
    Ok(())
}

fn validate_nonempty_string(
    value: &str,
    field: &str,
    max_bytes: usize,
) -> Result<(), ValidationError> {
    if value.is_empty() || value.len() > max_bytes || value.chars().any(char::is_control) {
        return invalid(format!(
            "{field} must be non-empty, bounded, and contain no control characters"
        ));
    }
    Ok(())
}

fn is_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
}

fn is_fact_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
}

fn is_local_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn invalid<T>(message: impl Into<String>) -> Result<T, ValidationError> {
    Err(ValidationError::InvalidPayload(message.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const VECTOR: &str = r#"{"schema":"jz.document_requirements.v1","document_list_id":"sample","scope":{"family_id":"family.sample","pathway_ids":["path.a"],"stages":["stage.one"],"jurisdictions":[],"locales":[],"coverage":"complete","effective_from":null,"effective_until":null},"inputs":[],"requirements":[{"requirement_id":"req.alpha","document_type":"sample_document","label":"Sample document","requirement_class":"required","subject":{"scope":"case","roles":[]},"when":null,"repeat":null,"evidence_refs":[{"revision_id":"rev.1","unit_id":"unit.1","source_snapshot_date":"2026-09-28","source_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","authority_tier":"primary_source","scope":{"family_id":"family.sample","pathway_ids":["path.a"],"stages":["stage.one"],"jurisdictions":[],"locales":[]}}],"exceptions":[],"fulfillment":{"op":"document","part_id":"part.original","document_type":"sample_document","count":1,"shared":false,"when":null,"evidence_refs":[{"revision_id":"rev.1","unit_id":"unit.1","source_snapshot_date":"2026-09-28","source_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","authority_tier":"primary_source","scope":{"family_id":"family.sample","pathway_ids":["path.a"],"stages":["stage.one"],"jurisdictions":[],"locales":[]}}]},"official_submission":{"notes":{"state":"unknown"},"upload_slot":{"state":"unknown"}}}]}"#;

    #[test]
    fn canonical_payload_vector_is_stable_and_whitespace_independent() {
        let validated = validate(VECTOR.as_bytes()).unwrap();
        let reordered = validate(
            br#"{
                "requirements":[{"official_submission":{"upload_slot":{"state":"unknown"},"notes":{"state":"unknown"}},"fulfillment":{"evidence_refs":[{"scope":{"locales":[],"jurisdictions":[],"stages":["stage.one"],"pathway_ids":["path.a"],"family_id":"family.sample"},"authority_tier":"primary_source","source_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","source_snapshot_date":"2026-09-28","unit_id":"unit.1","revision_id":"rev.1"}],"shared":false,"count":1,"document_type":"sample_document","part_id":"part.original","op":"document","when":null},"exceptions":[],"evidence_refs":[{"scope":{"locales":[],"jurisdictions":[],"stages":["stage.one"],"pathway_ids":["path.a"],"family_id":"family.sample"},"authority_tier":"primary_source","source_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","source_snapshot_date":"2026-09-28","unit_id":"unit.1","revision_id":"rev.1"}],"repeat":null,"when":null,"subject":{"roles":[],"scope":"case"},"requirement_class":"required","label":"Sample document","document_type":"sample_document","requirement_id":"req.alpha"}],
                "inputs":[],
                "scope":{"effective_until":null,"effective_from":null,"coverage":"complete","locales":[],"jurisdictions":[],"stages":["stage.one"],"pathway_ids":["path.a"],"family_id":"family.sample"},
                "document_list_id":"sample",
                "schema":"jz.document_requirements.v1"
            }"#,
        )
        .unwrap();
        assert_eq!(
            validated.canonical_payload_bytes(),
            reordered.canonical_payload_bytes()
        );
        assert_eq!(validated.payload_sha256(), reordered.payload_sha256());
        assert_eq!(
            std::str::from_utf8(validated.canonical_payload_bytes()).unwrap(),
            r#"{"document_list_id":"sample","inputs":[],"requirements":[{"document_type":"sample_document","evidence_refs":[{"authority_tier":"primary_source","revision_id":"rev.1","scope":{"family_id":"family.sample","jurisdictions":[],"locales":[],"pathway_ids":["path.a"],"stages":["stage.one"]},"source_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","source_snapshot_date":"2026-09-28","unit_id":"unit.1"}],"exceptions":[],"fulfillment":{"count":1,"document_type":"sample_document","evidence_refs":[{"authority_tier":"primary_source","revision_id":"rev.1","scope":{"family_id":"family.sample","jurisdictions":[],"locales":[],"pathway_ids":["path.a"],"stages":["stage.one"]},"source_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","source_snapshot_date":"2026-09-28","unit_id":"unit.1"}],"op":"document","part_id":"part.original","shared":false,"when":null},"label":"Sample document","official_submission":{"notes":{"state":"unknown"},"upload_slot":{"state":"unknown"}},"repeat":null,"requirement_class":"required","requirement_id":"req.alpha","subject":{"roles":[],"scope":"case"},"when":null}],"schema":"jz.document_requirements.v1","scope":{"coverage":"complete","effective_from":null,"effective_until":null,"family_id":"family.sample","jurisdictions":[],"locales":[],"pathway_ids":["path.a"],"stages":["stage.one"]}}"#
        );
        assert_eq!(
            validated.payload_sha256(),
            "f5bc20c2a70d1b1ba1814a014f95f08846a7d98aef4cca70e8a0f86f6ad68669"
        );
    }

    #[test]
    fn strict_json_rejects_duplicate_keys_and_unsupported_schema_features() {
        let duplicate =
            br#"{"schema":"jz.document_requirements.v1","schema":"jz.document_requirements.v1"}"#;
        assert!(matches!(
            validate(duplicate),
            Err(ValidationError::DuplicateJsonKey)
        ));

        let mut unsupported = serde_json::from_str::<Value>(VECTOR).unwrap();
        unsupported["requirements"][0]["when"] =
            json!({"op":"greater_than","path":"x","value":{"type":"integer","value":1}});
        assert!(matches!(
            validate(unsupported.to_string().as_bytes()),
            Err(ValidationError::InvalidPayload(_))
        ));
        let mut unsupported_scope: Value = serde_json::from_str(VECTOR).unwrap();
        unsupported_scope["scope"]["unexpected"] = json!("value");
        assert!(matches!(
            validate(unsupported_scope.to_string().as_bytes()),
            Err(ValidationError::InvalidPayload(_))
        ));
        let mut extra_literal_field: Value = serde_json::from_str(VECTOR).unwrap();
        extra_literal_field["inputs"] = json!([{
            "path":"case.answer",
            "value_type":"boolean",
            "scope":{"kind":"case"}
        }]);
        extra_literal_field["requirements"][0]["when"] = json!({
            "op":"eq",
            "path":"case.answer",
            "value":{"type":"boolean","value":true,"ignored":true},
            "evidence_refs":[evidence_ref_json()]
        });
        assert!(matches!(
            validate(extra_literal_field.to_string().as_bytes()),
            Err(ValidationError::InvalidPayload(_))
        ));
    }

    #[test]
    fn strict_json_bounds_depth_and_rejects_floats() {
        let deep = format!(
            "{}null{}",
            "[".repeat(MAX_JSON_DEPTH + 3),
            "]".repeat(MAX_JSON_DEPTH + 3)
        );
        assert!(matches!(
            validate(deep.as_bytes()),
            Err(ValidationError::JsonTooDeep)
        ));
        let float = VECTOR.replace("\"inputs\":[]", "\"inputs\":[],\"unused\":1.5");
        assert!(matches!(
            validate(float.as_bytes()),
            Err(ValidationError::UnsupportedNumber) | Err(ValidationError::InvalidPayload(_))
        ));
    }

    fn conditional_payload(coverage: ScopeCoverage) -> ValidatedDocumentList {
        let mut value: Value = serde_json::from_str(VECTOR).unwrap();
        value["scope"]["coverage"] = json!(match coverage {
            ScopeCoverage::Complete => "complete",
            ScopeCoverage::Partial => "partial",
            ScopeCoverage::Unknown => "unknown",
        });
        value["inputs"] = json!([
            {"path":"case.answer","value_type":"boolean","scope":{"kind":"case"}},
            {"path":"subject.active","value_type":"boolean","scope":{"kind":"occurrence","axis_id":"people"}}
        ]);
        value["requirements"][0]["when"] = json!({"op":"all","terms":[
            {"op":"eq","path":"case.answer","value":{"type":"boolean","value":true},"evidence_refs":[evidence_ref_json()]},
            {"op":"eq","path":"subject.active","value":{"type":"boolean","value":true},"evidence_refs":[evidence_ref_json()]}
        ],"evidence_refs":[evidence_ref_json()]});
        value["requirements"][0]["subject"] =
            json!({"scope":"person","roles":["principal_applicant"]});
        value["requirements"][0]["repeat"] =
            json!({"axis_id":"people","dedupe_key":"subject_and_occurrence"});
        validate(value.to_string().as_bytes()).unwrap()
    }

    fn evidence_ref_json() -> Value {
        json!({
            "revision_id":"rev.1",
            "unit_id":"unit.1",
            "source_snapshot_date":"2026-09-28",
            "source_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "authority_tier":"primary_source",
            "scope":{
                "family_id":"family.sample",
                "pathway_ids":["path.a"],
                "stages":["stage.one"],
                "jurisdictions":[],
                "locales":[]
            }
        })
    }

    fn context(pathway_id: &str, stage: &str) -> EvaluationContext {
        EvaluationContext {
            as_of: NaiveDate::from_ymd_opt(2026, 9, 28).unwrap(),
            pathway_id: pathway_id.into(),
            stage: stage.into(),
            jurisdiction: None,
            locale: None,
        }
    }

    fn facts(case_answer: FactState, complete: bool) -> LocalFacts {
        LocalFacts {
            completeness: if complete {
                FactsCompleteness::Complete
            } else {
                FactsCompleteness::Incomplete
            },
            case_facts: BTreeMap::from([("case.answer".into(), case_answer)]),
            repeat_axes: BTreeMap::from([(
                "people".into(),
                RepeatedFactSet {
                    complete,
                    instances: vec![FactInstance {
                        local_subject_id: Some("person.local-1".into()),
                        local_subject_role: Some("principal_applicant".into()),
                        occurrence_key: "person.1".into(),
                        facts: BTreeMap::from([(
                            "subject.active".into(),
                            FactState::Known {
                                value: FactValue::Boolean(true),
                            },
                        )]),
                    }],
                },
            )]),
        }
    }

    #[test]
    fn missing_facts_remain_unknown_and_incomplete_repeat_adds_scope_incomplete_row() {
        let rules = conditional_payload(ScopeCoverage::Complete);
        let local = LocalFacts {
            completeness: FactsCompleteness::Incomplete,
            case_facts: BTreeMap::new(),
            repeat_axes: BTreeMap::from([(
                "people".into(),
                RepeatedFactSet {
                    complete: false,
                    instances: vec![],
                },
            )]),
        };
        let report = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(report.scope_status, ScopeStatus::Complete);
        assert_eq!(report.facts_completeness, FactsCompleteness::Incomplete);
        assert_eq!(report.requirements.len(), 1);
        assert_eq!(report.requirements[0].condition, TruthValue::Unknown);
        assert_eq!(
            report.requirements[0].status,
            RequirementStatus::ScopeIncomplete
        );
        assert_eq!(report.requirements[0].unknown_facts, ["axis.people"]);
    }

    #[test]
    fn three_valued_truth_tables_preserve_false_and_unknown_and_true_or_unknown() {
        let rules = conditional_payload(ScopeCoverage::Complete);
        let mut local = facts(
            FactState::Known {
                value: FactValue::Boolean(false),
            },
            true,
        );
        local.repeat_axes.get_mut("people").unwrap().instances[0]
            .facts
            .remove("subject.active");
        let report = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(report.requirements[0].condition, TruthValue::False);
        assert_eq!(
            report.requirements[0].status,
            RequirementStatus::NotApplicable
        );
        assert_eq!(report.requirements[0].unknown_facts, ["subject.active"]);
        assert_eq!(
            fulfillment_applicability(&report.requirements[0].fulfillment),
            TruthValue::False
        );

        let mut value: Value = serde_json::from_slice(rules.canonical_payload_bytes()).unwrap();
        value["requirements"][0]["when"] = json!({"op":"any","terms":[
            {"op":"eq","path":"case.answer","value":{"type":"boolean","value":true},"evidence_refs":[evidence_ref_json()]},
            {"op":"eq","path":"subject.active","value":{"type":"boolean","value":true},"evidence_refs":[evidence_ref_json()]}
        ],"evidence_refs":[evidence_ref_json()]});
        let any_rules = validate(value.to_string().as_bytes()).unwrap();
        let mut true_or_unknown = local.clone();
        true_or_unknown.case_facts.insert(
            "case.answer".into(),
            FactState::Known {
                value: FactValue::Boolean(true),
            },
        );
        let report = evaluate(
            &any_rules,
            &true_or_unknown,
            &context("path.a", "stage.one"),
        )
        .unwrap();
        assert_eq!(report.requirements[0].condition, TruthValue::True);
        assert_eq!(report.requirements[0].unknown_facts, ["subject.active"]);
        assert_eq!(report.requirements[0].status, RequirementStatus::Required);

        value["requirements"][0]["when"] = json!({
            "op":"not",
            "term":{"op":"eq","path":"case.answer","value":{"type":"boolean","value":true},"evidence_refs":[evidence_ref_json()]},
            "evidence_refs":[evidence_ref_json()]
        });
        let not_rules = validate(value.to_string().as_bytes()).unwrap();
        true_or_unknown.case_facts.remove("case.answer");
        let report = evaluate(
            &not_rules,
            &true_or_unknown,
            &context("path.a", "stage.one"),
        )
        .unwrap();
        assert_eq!(report.requirements[0].condition, TruthValue::Unknown);
        assert_eq!(
            report.requirements[0].status,
            RequirementStatus::ConditionalUnresolved
        );
    }

    #[test]
    fn partial_or_unmatched_scope_is_never_reported_as_complete_or_not_applicable() {
        let partial = conditional_payload(ScopeCoverage::Partial);
        let report = evaluate(
            &partial,
            &facts(
                FactState::Known {
                    value: FactValue::Boolean(true),
                },
                true,
            ),
            &context("path.a", "stage.one"),
        )
        .unwrap();
        assert_eq!(report.scope_status, ScopeStatus::Partial);

        let out_of_scope = evaluate(
            &partial,
            &facts(
                FactState::Known {
                    value: FactValue::Boolean(true),
                },
                true,
            ),
            &context("other.path", "stage.one"),
        )
        .unwrap();
        assert_eq!(out_of_scope.scope_status, ScopeStatus::OutOfScope);
        assert_eq!(out_of_scope.requirements[0].condition, TruthValue::Unknown);
        assert_eq!(
            out_of_scope.requirements[0].status,
            RequirementStatus::ScopeIncomplete
        );
    }

    #[test]
    fn repeated_instance_keys_and_report_hash_are_deterministic() {
        let rules = conditional_payload(ScopeCoverage::Complete);
        let local = facts(
            FactState::Known {
                value: FactValue::Boolean(true),
            },
            true,
        );
        let first = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        let second = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(
            first.requirements[0].instance_key.as_deref(),
            Some("9:req.alpha|14:person.local-1|8:person.1")
        );
        assert_eq!(first.result_sha256, second.result_sha256);
        assert_eq!(
            first.canonical_json_bytes().unwrap(),
            second.canonical_json_bytes().unwrap()
        );
        assert_eq!(first.requirements[0].status, RequirementStatus::Required);
    }

    #[test]
    fn same_occurrence_key_is_allowed_for_distinct_subjects_and_rejected_per_subject() {
        let rules = conditional_payload(ScopeCoverage::Complete);
        let mut local = facts(
            FactState::Known {
                value: FactValue::Boolean(true),
            },
            true,
        );
        let mut second = local.repeat_axes["people"].instances[0].clone();
        second.local_subject_id = Some("person.local-2".into());
        local
            .repeat_axes
            .get_mut("people")
            .unwrap()
            .instances
            .push(second.clone());

        let report = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(report.requirements.len(), 2);
        assert_ne!(
            report.requirements[0].instance_key,
            report.requirements[1].instance_key
        );

        local
            .repeat_axes
            .get_mut("people")
            .unwrap()
            .instances
            .push(second);
        assert!(matches!(
            evaluate(&rules, &local, &context("path.a", "stage.one")),
            Err(EvaluationError::InvalidFactData)
        ));
    }

    #[test]
    fn repeated_person_without_local_identity_stays_unresolved() {
        let rules = conditional_payload(ScopeCoverage::Complete);
        let mut local = facts(
            FactState::Known {
                value: FactValue::Boolean(true),
            },
            true,
        );
        local.repeat_axes.get_mut("people").unwrap().instances[0].local_subject_id = None;

        let report = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(report.requirements[0].instance_key, None);
        assert_eq!(
            report.requirements[0].subject_applicability,
            TruthValue::Unknown
        );
        assert_eq!(report.requirements[0].condition, TruthValue::Unknown);
        assert_eq!(
            report.requirements[0].status,
            RequirementStatus::ConditionalUnresolved
        );
        assert_eq!(report.requirements[0].unknown_facts, ["subject.identity"]);
    }

    #[test]
    fn non_repeated_person_and_organization_requirements_are_scope_incomplete() {
        for subject_scope in ["person", "organization"] {
            let mut value: Value = serde_json::from_str(VECTOR).unwrap();
            value["requirements"][0]["subject"] = json!({
                "scope":subject_scope,
                "roles":["principal_applicant"]
            });
            let rules = validate(value.to_string().as_bytes()).unwrap();
            let local = LocalFacts {
                completeness: FactsCompleteness::Complete,
                case_facts: BTreeMap::new(),
                repeat_axes: BTreeMap::new(),
            };

            let report = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
            assert_eq!(
                report.requirements[0].status,
                RequirementStatus::ScopeIncomplete
            );
            assert_eq!(
                report.requirements[0].subject_applicability,
                TruthValue::Unknown
            );
            assert_eq!(report.requirements[0].unknown_facts, ["subject.instances"]);
            assert_eq!(
                fulfillment_applicability(&report.requirements[0].fulfillment),
                TruthValue::Unknown
            );
        }
    }

    #[test]
    fn jurisdiction_scope_requires_explicit_matching_context() {
        let mut value: Value = serde_json::from_str(VECTOR).unwrap();
        value["scope"]["jurisdictions"] = json!(["jurisdiction.ca"]);
        let rules = validate(value.to_string().as_bytes()).unwrap();
        let local = LocalFacts {
            completeness: FactsCompleteness::Complete,
            case_facts: BTreeMap::new(),
            repeat_axes: BTreeMap::new(),
        };

        let missing = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(missing.scope_status, ScopeStatus::ContextIncomplete);
        assert_eq!(
            missing.requirements[0].status,
            RequirementStatus::ScopeIncomplete
        );
        assert_eq!(missing.requirements[0].condition, TruthValue::Unknown);

        let mut outside = context("path.a", "stage.one");
        outside.jurisdiction = Some("jurisdiction.us".into());
        let report = evaluate(&rules, &local, &outside).unwrap();
        assert_eq!(report.scope_status, ScopeStatus::OutOfScope);

        let mut scoped_value: Value = serde_json::from_str(VECTOR).unwrap();
        scoped_value["scope"]["jurisdictions"] = json!(["jurisdiction.ca"]);
        scoped_value["scope"]["locales"] = json!(["locale.en"]);
        let scoped_rules = validate(scoped_value.to_string().as_bytes()).unwrap();
        let mut missing_jurisdiction_wrong_locale = context("path.a", "stage.one");
        missing_jurisdiction_wrong_locale.locale = Some("locale.fr".into());
        let report = evaluate(&scoped_rules, &local, &missing_jurisdiction_wrong_locale).unwrap();
        assert_eq!(report.scope_status, ScopeStatus::OutOfScope);
    }

    #[test]
    fn fulfillment_ast_and_exception_evidence_are_evaluated_three_valuedly() {
        let mut value: Value = serde_json::from_str(VECTOR).unwrap();
        value["inputs"] = json!([{
            "path":"case.translation_required",
            "value_type":"boolean",
            "scope":{"kind":"case"}
        }]);
        let translation_condition = json!({
            "op":"eq",
            "path":"case.translation_required",
            "value":{"type":"boolean","value":true},
            "evidence_refs":[evidence_ref_json()]
        });
        value["requirements"][0]["fulfillment"] = json!({
            "op":"all_of",
            "parts":[
                {
                    "op":"document",
                    "part_id":"part.original",
                    "document_type":"sample_document",
                    "count":1,
                    "shared":false,
                    "when":null,
                    "evidence_refs":[evidence_ref_json()]
                },
                {
                    "op":"translation",
                    "part_id":"part.translation",
                    "count":1,
                    "shared":true,
                    "when":translation_condition,
                    "evidence_refs":[evidence_ref_json()]
                }
            ]
        });
        value["requirements"][0]["exceptions"] = json!([{
            "exception_id":"exception.sample",
            "effect":"not_applicable",
            "when":{
                "op":"eq",
                "path":"case.translation_required",
                "value":{"type":"boolean","value":false},
                "evidence_refs":[evidence_ref_json()]
            },
            "evidence_refs":[evidence_ref_json()]
        }]);
        let rules = validate(value.to_string().as_bytes()).unwrap();

        let mut local = LocalFacts {
            completeness: FactsCompleteness::Complete,
            case_facts: BTreeMap::from([(
                "case.translation_required".into(),
                FactState::Known {
                    value: FactValue::Boolean(true),
                },
            )]),
            repeat_axes: BTreeMap::new(),
        };
        let report = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(report.requirements[0].status, RequirementStatus::Required);
        assert_eq!(
            report.requirements[0].exceptions[0].condition,
            TruthValue::False
        );
        match &report.requirements[0].fulfillment {
            FulfillmentEvaluation::AllOf {
                applicability,
                parts,
                ..
            } => {
                assert_eq!(*applicability, TruthValue::True);
                assert_eq!(parts.len(), 2);
                assert!(matches!(
                    &parts[1],
                    FulfillmentEvaluation::Translation {
                        applicability: TruthValue::True,
                        count: 1,
                        shared: true,
                        ..
                    }
                ));
            }
            other => panic!("unexpected fulfillment result: {other:?}"),
        }

        local.case_facts.insert(
            "case.translation_required".into(),
            FactState::Known {
                value: FactValue::Boolean(false),
            },
        );
        let excepted = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(
            excepted.requirements[0].status,
            RequirementStatus::NotApplicable
        );
        assert_eq!(
            fulfillment_applicability(&excepted.requirements[0].fulfillment),
            TruthValue::False
        );
        match &excepted.requirements[0].fulfillment {
            FulfillmentEvaluation::AllOf { parts, .. } => {
                assert!(parts
                    .iter()
                    .all(|part| fulfillment_applicability(part) == TruthValue::False));
            }
            other => panic!("unexpected fulfillment result: {other:?}"),
        }

        local.case_facts.insert(
            "case.translation_required".into(),
            FactState::Unknown {
                reason: UnknownFactReason::NotConfirmed,
            },
        );
        let report = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(
            report.requirements[0].status,
            RequirementStatus::ConditionalUnresolved
        );
        assert_eq!(
            report.requirements[0].exceptions[0].condition,
            TruthValue::Unknown
        );
        assert_eq!(
            fulfillment_applicability(&report.requirements[0].fulfillment),
            TruthValue::Unknown
        );

        let mut one_of_value: Value =
            serde_json::from_slice(rules.canonical_payload_bytes()).unwrap();
        one_of_value["requirements"][0]["exceptions"] = json!([]);
        one_of_value["requirements"][0]["fulfillment"] = json!({
            "op":"one_of",
            "parts":[
                {
                    "op":"document",
                    "part_id":"part.alternative-a",
                    "document_type":"sample_document_a",
                    "count":1,
                    "shared":false,
                    "when":null,
                    "evidence_refs":[evidence_ref_json()]
                },
                {
                    "op":"translation",
                    "part_id":"part.alternative-b",
                    "count":1,
                    "shared":false,
                    "when":translation_condition,
                    "evidence_refs":[evidence_ref_json()]
                }
            ]
        });
        let one_of_rules = validate(one_of_value.to_string().as_bytes()).unwrap();
        let one_of_report =
            evaluate(&one_of_rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(
            fulfillment_applicability(&one_of_report.requirements[0].fulfillment),
            TruthValue::True
        );
    }

    #[test]
    fn aggregate_output_cap_rejects_before_expanding_many_repeat_rows() {
        let mut value: Value = serde_json::from_str(VECTOR).unwrap();
        let mut second = value["requirements"][0].clone();
        second["requirement_id"] = json!("req.beta");
        let mut third = second.clone();
        third["requirement_id"] = json!("req.gamma");
        value["requirements"] = json!([value["requirements"][0].clone(), second, third]);
        value["requirements"][0]["subject"] = json!({
            "scope":"person",
            "roles":["principal_applicant"]
        });
        value["requirements"][1]["subject"] = value["requirements"][0]["subject"].clone();
        value["requirements"][2]["subject"] = value["requirements"][0]["subject"].clone();
        value["requirements"][0]["repeat"] = json!({
            "axis_id":"people",
            "dedupe_key":"subject_and_occurrence"
        });
        value["requirements"][1]["repeat"] = value["requirements"][0]["repeat"].clone();
        value["requirements"][2]["repeat"] = value["requirements"][0]["repeat"].clone();
        let rules = validate(value.to_string().as_bytes()).unwrap();
        let instances = (0..40_000)
            .map(|index| FactInstance {
                local_subject_id: Some(format!("subject.{index}")),
                local_subject_role: Some("principal_applicant".into()),
                occurrence_key: format!("occurrence.{index}"),
                facts: BTreeMap::new(),
            })
            .collect();
        let local = LocalFacts {
            completeness: FactsCompleteness::Complete,
            case_facts: BTreeMap::new(),
            repeat_axes: BTreeMap::from([(
                "people".into(),
                RepeatedFactSet {
                    complete: true,
                    instances,
                },
            )]),
        };
        assert!(matches!(
            evaluate(&rules, &local, &context("path.a", "stage.one")),
            Err(EvaluationError::TooManyEvaluationResults)
        ));
    }

    #[test]
    fn evaluation_result_hash_vector_is_stable() {
        let rules = validate(VECTOR.as_bytes()).unwrap();
        let local = LocalFacts {
            completeness: FactsCompleteness::Complete,
            case_facts: BTreeMap::new(),
            repeat_axes: BTreeMap::new(),
        };
        let report = evaluate(&rules, &local, &context("path.a", "stage.one")).unwrap();
        assert_eq!(
            report.result_sha256,
            "e2f6c33a175002697044508af23492b34fe43f2dc6a351a058a579a464197721"
        );
        assert_eq!(
            String::from_utf8(report.canonical_json_bytes().unwrap()).unwrap(),
            r#"{"context":{"as_of":"2026-09-28","jurisdiction":null,"locale":null,"pathway_id":"path.a","stage":"stage.one"},"document_list_id":"sample","document_list_sha256":"f5bc20c2a70d1b1ba1814a014f95f08846a7d98aef4cca70e8a0f86f6ad68669","facts_completeness":"complete","requirements":[{"condition":"true","exceptions":[],"fulfillment":{"applicability":"true","count":1,"op":"document","part_id":"part.original","shared":false,"unknown_facts":[]},"instance_key":null,"local_subject_role":null,"requirement_id":"req.alpha","status":"required","subject":{"roles":[],"scope":"case"},"subject_applicability":"true","unknown_facts":[]}],"result_sha256":"e2f6c33a175002697044508af23492b34fe43f2dc6a351a058a579a464197721","schema":"jz.document_requirements.evaluation.v1","scope_status":"complete"}"#
        );
    }
}

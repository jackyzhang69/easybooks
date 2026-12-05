//! Bridge application requirements (`anyone.bridge.application-requirements.v1`).
use super::{apply_data, humanize, invalid, SourceError};
use serde_json::{json, Value};

pub(super) fn read(doc: &Value, data: Option<&Value>) -> Result<Value, SourceError> {
    let mut fields = Vec::new();
    let mut rules = Vec::new();
    let mut groups = Vec::new();
    for (key, is_task) in [("facts", false), ("task_inputs", true)] {
        let requirements = doc
            .get(key)
            .and_then(Value::as_array)
            .ok_or_else(|| invalid(format!("{key} must be an array")))?;
        for (index, requirement) in requirements.iter().enumerate() {
            let path = requirement["ref"].as_str().unwrap_or("");
            let group = if is_task {
                "task"
            } else {
                requirement["role"].as_str().unwrap_or("")
            };
            if !groups.iter().any(|g: &Value| g["key"] == group) {
                groups.push(json!({"key":group,"name":if is_task { "This application".to_owned() } else { humanize(group) },"row":null,"context":[]}));
            }
            let label = humanize(if is_task {
                path.strip_prefix("task.").unwrap_or(path)
            } else {
                requirement["fact"].as_str().unwrap_or(path)
            });
            let used = requirement["forms"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let control = match requirement["domain"].as_array() {
                Some(values) => json!({"kind":"select","values":values}),
                None => json!({"kind":"text"}),
            };
            fields.push(json!({"path":path,"label":label,"required":false,"group":group,"help":format!("Used in: {used}"),"control":control}));
            if let Some(targets) = requirement["targets"].as_array() {
                if let Some(condition) = targets
                    .first()
                    .map(|t| &t["applies_when"])
                    .filter(|c| !c.is_null())
                {
                    if targets.iter().all(|t| &t["applies_when"] == condition) {
                        let trigger = condition["task_input"].as_str().unwrap_or("");
                        let values: Vec<&str> = condition["in"]
                            .as_array()
                            .ok_or_else(|| {
                                invalid(format!(
                                    "{key}[{index}].targets[0].applies_when.in must be an array"
                                ))
                            })?
                            .iter()
                            .filter_map(Value::as_str)
                            .collect();
                        let normalized: Vec<String> = values
                            .iter()
                            .map(|s| s.to_lowercase().replace('-', " "))
                            .collect();
                        rules.push(json!({"effect":"forbidden","field":path,"when_field":trigger,"not_in":normalized,"explain":format!("Only needed when {} is {}.",humanize(trigger.strip_prefix("task.").unwrap_or(trigger)), values.join(" or "))}));
                    }
                }
            }
        }
    }
    apply_data(&mut fields, data)?;
    let hash = doc["contract_sha256"].as_str().unwrap_or("");
    let name = doc
        .get("forms")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("forms must be an array"))?
        .iter()
        .filter_map(|f| f["form_id"].as_str())
        .collect::<Vec<_>>()
        .join(" + ");
    Ok(
        json!({"schema":"jz.input_form.v1","session_id":format!("bridge-{}",hash.chars().take(12).collect::<String>()),"form_name":name,"product":"AnyOne Bridge","expires_at":null,"skip_target":null,"fields":fields,"groups":groups,"rules":rules,"known":{},"manual":[],"skipped":[]}),
    )
}

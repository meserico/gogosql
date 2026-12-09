//! The optional assistant's client: one blocking HTTP call per question, run on the task service.
//! **Strategy** (GoF): the same question goes to Anthropic's Messages API, any OpenAI-compatible
//! chat-completions endpoint, or a local Ollama, chosen in the preferences. The key is the user's
//! own and stays in the system keychain.

use gogosql_abstractions::{AiProvider, AiSettings, ErrorDetail, GgsError, GgsResult};
use serde_json::{Value, json};
use std::time::Duration;

/// The keychain name of the assistant's API key.
pub const KEY_SECRET: &str = "assistant.apiKey";

/// What the assistant is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    /// Write SQL from a request in plain words.
    WriteSql,
    /// Explain an error message.
    ExplainError,
    /// Explain a query or an execution plan.
    Explain,
}

/// The system prompt of a task, for an engine.
pub fn system_prompt(task: Task, engine: &str) -> String {
    match task {
        Task::WriteSql => format!(
            "You are a SQL assistant inside a database client. The database engine is {engine}. \
             Answer with exactly one SQL statement (or a short script) for that engine inside a \
             ```sql code block, followed by at most two sentences of explanation. Never invent \
             tables or columns that are not in the schema you are given; if the schema is \
             missing, use clear placeholder names."
        ),
        Task::ExplainError => format!(
            "You are a SQL assistant inside a database client for {engine}. Explain the error \
             the user shows you in plain words, name the likely cause, and propose a corrected \
             statement in a ```sql code block when one applies. Be brief."
        ),
        Task::Explain => format!(
            "You are a SQL assistant inside a database client for {engine}. Explain what the \
             query or execution plan the user shows does, step by step, and point out costly \
             operations and possible indexes. Be brief."
        ),
    }
}

/// The model used when the preferences name none.
pub fn default_model(provider: AiProvider) -> &'static str {
    match provider {
        AiProvider::Anthropic => "claude-sonnet-4-5",
        AiProvider::OpenAiCompatible => "gpt-4o-mini",
        AiProvider::Ollama => "llama3.1",
    }
}

/// An assistant failure with its code and localized message; `technical` keeps the transport's
/// own words for the details.
fn ai_error(key: &str, code: &str, technical: impl Into<String>) -> GgsError {
    let technical = technical.into();
    GgsError::detailed(
        ErrorDetail::new(key)
            .code(code)
            .arg(&technical)
            .technical(technical),
    )
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(180)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn post(url: &str, headers: &[(&str, String)], body: &Value) -> GgsResult<Value> {
    let mut request = agent().post(url).header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    let mut response = request
        .send_json(body)
        .map_err(|e| ai_error("Assistant_ErrorUnreachable", "GGS-AI-0002", e.to_string()))?;
    let status = response.status();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|e| ai_error("Assistant_ErrorUnreadable", "GGS-AI-0003", e.to_string()))?;
    if !status.is_success() {
        return Err(ai_error(
            "Assistant_ErrorStatus",
            "GGS-AI-0004",
            format!("{status}: {}", text.chars().take(600).collect::<String>()),
        ));
    }
    serde_json::from_str(&text)
        .map_err(|e| ai_error("Assistant_ErrorNotJson", "GGS-AI-0005", e.to_string()))
}

/// Asks once and returns the answer's text.
pub fn ask(settings: &AiSettings, api_key: &str, system: &str, user: &str) -> GgsResult<String> {
    let model = if settings.model.trim().is_empty() {
        default_model(settings.provider).to_string()
    } else {
        settings.model.trim().to_string()
    };
    let base = if settings.base_url.trim().is_empty() {
        settings.provider.default_url().to_string()
    } else {
        settings.base_url.trim().trim_end_matches('/').to_string()
    };
    match settings.provider {
        AiProvider::Anthropic => {
            if api_key.is_empty() {
                return Err(GgsError::detailed(
                    ErrorDetail::new("Assistant_ErrorNoKey").code("GGS-AI-0001"),
                ));
            }
            let body = json!({
                "model": model,
                "max_tokens": 2048,
                "system": system,
                "messages": [{"role": "user", "content": user}],
            });
            let answer = post(
                &format!("{base}/v1/messages"),
                &[
                    ("x-api-key", api_key.to_string()),
                    ("anthropic-version", "2023-06-01".to_string()),
                ],
                &body,
            )?;
            Ok(answer["content"]
                .as_array()
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default())
        }
        AiProvider::OpenAiCompatible => {
            let body = json!({
                "model": model,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": user},
                ],
            });
            let headers: Vec<(&str, String)> = if api_key.is_empty() {
                Vec::new()
            } else {
                vec![("authorization", format!("Bearer {api_key}"))]
            };
            let answer = post(&format!("{base}/chat/completions"), &headers, &body)?;
            Ok(answer["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_string())
        }
        AiProvider::Ollama => {
            let body = json!({
                "model": model,
                "stream": false,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": user},
                ],
            });
            let answer = post(&format!("{base}/api/chat"), &[], &body)?;
            Ok(answer["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_string())
        }
    }
}

/// The first fenced block tagged as SQL (any case: `sql`, `SQL`, `postgresql`, `tsql`…), else
/// the first fenced block, trimmed. The rest of the opening fence line is never part of the
/// statement.
pub fn extract_sql(answer: &str) -> Option<String> {
    let mut first = None;
    let mut rest = answer;
    while let Some(open) = rest.find("```") {
        let after = &rest[open + 3..];
        // An unterminated fence ends the search; a block found before it still counts.
        let Some(line_end) = after.find('\n') else {
            break;
        };
        let tag = after[..line_end].trim();
        let body = &after[line_end + 1..];
        let Some(end) = body.find("```") else {
            break;
        };
        let sql = body[..end].trim();
        if !sql.is_empty() {
            if tag.to_ascii_lowercase().contains("sql") {
                return Some(sql.to_string());
            }
            first.get_or_insert(sql);
        }
        rest = &body[end + 3..];
    }
    first.map(str::to_string)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sql_blocks_are_found() {
        assert_eq!(
            super::extract_sql("Here:\n```sql\nSELECT 1;\n```\nDone").as_deref(),
            Some("SELECT 1;")
        );
        assert_eq!(super::extract_sql("no code"), None);
        for tag in ["SQL", "postgresql", "tsql", ""] {
            assert_eq!(
                super::extract_sql(&format!("```{tag}\nSELECT 2\n```")).as_deref(),
                Some("SELECT 2"),
                "{tag}"
            );
        }
        assert_eq!(
            super::extract_sql("```text\nnote\n```\n```SQL\nSELECT 3\n```").as_deref(),
            Some("SELECT 3")
        );
        // A later fence left open does not lose the block before it.
        assert_eq!(
            super::extract_sql("```text\nnote\n```\nthen ```").as_deref(),
            Some("note")
        );
        assert_eq!(
            super::extract_sql("```sql\nSELECT 4\n```\n```sql\nSELECT").as_deref(),
            Some("SELECT 4")
        );
    }
}

//! AnkiConnect（本机 127.0.0.1:8765）的最小封装：预览、制卡、去重。
//! 只依赖用户在模板里声明的 deck / note type / 字段映射，不做格式猜测。

use std::{collections::BTreeMap, time::Duration};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use studydeck_core::{AnkiCapability, Card};

const ENDPOINT: &str = "http://127.0.0.1:8765";

#[derive(Debug, Serialize)]
pub struct Preview {
    pub available: bool,
    pub reason: Option<String>,
    pub deck: String,
    pub note_type: String,
    pub fields: BTreeMap<String, String>,
    pub tags: Vec<String>,
    pub note_id: Option<String>,
}

impl Preview {
    pub fn unavailable(cap: &AnkiCapability, reason: String, note_id: Option<String>) -> Self {
        Self {
            available: false,
            reason: Some(reason),
            deck: cap.deck.trim().to_string(),
            note_type: cap.note_type.trim().to_string(),
            fields: BTreeMap::new(),
            tags: Vec::new(),
            note_id,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AddBody {
    pub deck: String,
    pub note_type: String,
    pub fields: BTreeMap<String, String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Reply<T> {
    result: Option<T>,
    error: Option<String>,
}

async fn call<T: DeserializeOwned>(action: &str, params: Value) -> Result<T, String> {
    let reply = reqwest::Client::new()
        .post(ENDPOINT)
        .timeout(Duration::from_secs(3))
        .json(&json!({ "action": action, "version": 6, "params": params }))
        .send()
        .await
        .map_err(|_| "连不上 AnkiConnect：先打开 Anki，并安装/启用 AnkiConnect".to_string())?
        .error_for_status()
        .map_err(|err| format!("AnkiConnect 返回 HTTP 错误：{err}"))?
        .json::<Reply<T>>()
        .await
        .map_err(|err| format!("AnkiConnect 返回格式异常：{err}"))?;
    if let Some(error) = reply.error {
        return Err(error);
    }
    reply
        .result
        .ok_or_else(|| "AnkiConnect 没有返回结果".to_string())
}

fn tag_for(card: &Card) -> String {
    format!("studydeck-card-{}", card.id.as_str())
}

fn tags_for(card: &Card, cap: &AnkiCapability) -> Vec<String> {
    let mut tags = vec!["studydeck".to_string(), tag_for(card)];
    for tag in &cap.tags {
        let tag = tag.trim().replace(char::is_whitespace, "_");
        if !tag.is_empty() && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

async fn find_note(card: &Card) -> Result<Option<String>, String> {
    let ids: Vec<i64> = call(
        "findNotes",
        json!({ "query": format!("tag:{}", tag_for(card)) }),
    )
    .await?;
    Ok(ids.first().map(|id| id.to_string()))
}

pub async fn preview(
    card: &Card,
    cap: &AnkiCapability,
    stored: Option<String>,
) -> Result<Preview, String> {
    let _: i64 = call("version", json!({})).await?;
    let names: Vec<String> = call(
        "modelFieldNames",
        json!({ "modelName": cap.note_type.trim() }),
    )
    .await
    .map_err(|_| format!("Anki 里没有 note type「{}」", cap.note_type))?;

    let mut fields = BTreeMap::new();
    for (name, source) in cap.resolved_fields() {
        if !names.iter().any(|item| item == &name) {
            return Err(format!(
                "note type「{}」没有字段「{name}」，可用字段：{}",
                cap.note_type,
                names.join(" / ")
            ));
        }
        fields.insert(name, source.text(card).trim().to_string());
    }

    let note_id = match stored {
        Some(id) => Some(id),
        None => find_note(card).await?,
    };
    Ok(Preview {
        available: true,
        reason: None,
        deck: cap.deck.trim().to_string(),
        note_type: cap.note_type.trim().to_string(),
        fields,
        tags: tags_for(card, cap),
        note_id,
    })
}

pub async fn add(body: &AddBody) -> Result<String, String> {
    let deck = body.deck.trim();
    let note_type = body.note_type.trim();
    if deck.is_empty() || note_type.is_empty() {
        return Err("deck 和 note type 不能为空".into());
    }
    if body.fields.is_empty() {
        return Err("至少需要一个 Anki 字段".into());
    }
    let fields = body
        .fields
        .iter()
        .map(|(name, value)| (name.clone(), to_anki_html(value)))
        .collect::<BTreeMap<_, _>>();
    let mut tags = body
        .tags
        .iter()
        .map(|tag| tag.trim().replace(char::is_whitespace, "_"))
        .filter(|tag| !tag.is_empty())
        .collect::<Vec<_>>();
    tags.sort();
    tags.dedup();

    let _: i64 = call("createDeck", json!({ "deck": deck })).await?;
    let note_id: Option<i64> = call(
        "addNote",
        json!({
            "note": {
                "deckName": deck,
                "modelName": note_type,
                "fields": fields,
                "tags": tags,
                "options": { "allowDuplicate": false, "duplicateScope": "deck" }
            }
        }),
    )
    .await?;
    note_id
        .map(|id| id.to_string())
        .ok_or_else(|| "Anki 没有写入这张卡（可能已存在重复笔记）".to_string())
}

/// Anki 字段是 HTML：转义后保留换行，避免 Markdown 整段挤成一行。
fn to_anki_html(text: &str) -> String {
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    escaped
        .lines()
        .map(|line| line.trim_start_matches('#').trim_start())
        .map(|line| line.trim_end())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("<br>")
}

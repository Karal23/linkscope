//! A fixed authority with redirects disabled. Never surface transport errors
//! because URLs contain the bot token.
use crate::text;
use curl::easy::{Easy, List};
use serde_json::{json, Value};
use std::time::Duration;

pub fn valid_token(value: &str) -> bool {
    let Some((id, secret)) = value.split_once(':') else {
        return false;
    };
    (5..=16).contains(&id.len())
        && id.bytes().all(|c| c.is_ascii_digit())
        && (25..=128).contains(&secret.len())
        && secret
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

#[derive(Debug)]
pub struct DeliveryError {
    pub message: &'static str,
    pub retry_after: Option<i64>,
}

impl DeliveryError {
    fn permanent(message: &'static str) -> Self {
        Self {
            message,
            retry_after: None,
        }
    }
    fn temporary(message: &'static str, seconds: i64) -> Self {
        Self {
            message,
            retry_after: Some(seconds),
        }
    }
}

impl std::fmt::Display for DeliveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}
impl std::error::Error for DeliveryError {}

fn payload(cfg: &Value, body: &str) -> Value {
    let mut data = json!({
        "chat_id": cfg["chatId"], "text": body.chars().take(4000).collect::<String>(),
        "link_preview_options": {"is_disabled":true}
    });
    if !cfg["topicId"].is_null() {
        data["message_thread_id"] = cfg["topicId"].clone();
    }
    data
}

fn post(token: &str, body: &Value) -> Result<(u32, Value), curl::Error> {
    let mut easy = Easy::new();
    easy.url(&format!("https://api.telegram.org/bot{token}/sendMessage"))?;
    easy.follow_location(false)?;
    easy.proxy("")?;
    easy.timeout(Duration::from_secs(10))?;
    let mut headers = List::new();
    headers.append("Content-Type: application/json")?;
    easy.http_headers(headers)?;
    easy.post_fields_copy(body.to_string().as_bytes())?;
    let mut raw = Vec::new();
    {
        let mut transfer = easy.transfer();
        transfer.write_function(|data| {
            raw.extend_from_slice(&data[..data.len().min(65_537 - raw.len())]);
            Ok(data.len())
        })?;
        transfer.perform()?;
    }
    let data = if raw.len() <= 65_536 {
        serde_json::from_slice(&raw).unwrap_or_default()
    } else {
        Value::Null
    };
    Ok((easy.response_code()?, data))
}

fn response(status: u32, data: &Value) -> Result<i64, DeliveryError> {
    if status == 200 && data["ok"] == true {
        if let Some(id) = data["result"]["message_id"].as_i64() {
            return Ok(id);
        }
    }
    Err(match data["error_code"].as_u64().unwrap_or(status.into()) {
        429 => {
            let delay = data["parameters"]["retry_after"]
                .as_i64()
                .unwrap_or(30)
                .clamp(1, 3600);
            DeliveryError::temporary("Telegram rate limit reached. Try again later.", delay)
        }
        401 | 404 => DeliveryError::permanent("Invalid bot token. Update the token and try again."),
        403 => DeliveryError::permanent(
            "The bot cannot post to this chat. Start the bot or add it to the group.",
        ),
        400 => DeliveryError::permanent("Check the chat ID and topic ID"),
        _ => DeliveryError::temporary("Telegram is temporarily unavailable", 30),
    })
}

pub fn send(cfg: &Value, body: &str) -> Result<i64, DeliveryError> {
    let token = text(&cfg["token"]);
    if !valid_token(token) {
        return Err(DeliveryError::permanent("Invalid bot token"));
    }
    let (status, data) = post(token, &payload(cfg, body))
        .map_err(|_| DeliveryError::temporary("Cannot reach Telegram", 30))?;
    response(status, &data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_errors_and_rate_limits() {
        let token = format!("123456:{}", "t".repeat(35));
        assert!(valid_token(&token));
        assert!(!valid_token(&format!("{token}/bad")));
        let body = payload(&json!({"chatId": "12345678", "topicId": 5}), "hello");
        assert_eq!(body["message_thread_id"], 5);
        assert_eq!(body["link_preview_options"]["is_disabled"], true);
        assert_eq!(
            response(200, &json!({"ok":true,"result":{"message_id":42}})).unwrap(),
            42
        );
        for (status, delay) in [
            (401, None),
            (403, None),
            (429, Some(120)),
            (500, Some(30)),
            (302, Some(30)),
        ] {
            let err = response(
                status,
                &json!({"description": token, "parameters": {"retry_after": 120}}),
            )
            .unwrap_err();
            assert_eq!(err.retry_after, delay);
            assert!(!err.message.contains(&token));
        }
    }
}

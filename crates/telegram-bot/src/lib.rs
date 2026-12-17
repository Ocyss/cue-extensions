use cue_extension_sdk::{
    ActionEvent, ActionKind, BotCapabilities, BotEvent, BotGuest, BotMessage, CommandEvent,
    ContentBlock, ExtensionGuest, ImageSource, MenuCommand, PollOutcome, TextEvent, TransportMode,
    WebhookOutcome, WebhookRequest, WsConnectSpec, WsControl, WsFrame, WsReaction,
    export_extension,
    prelude::*,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Default, Deserialize)]
struct TelegramConfig {
    #[serde(default)]
    bot_token: String,
    #[serde(default = "default_mode")]
    mode: String,
    #[serde(default)]
    default_chat_ids: String,
    #[serde(default)]
    webhook_secret: String,
    #[serde(default = "default_api_base")]
    api_base_url: String,
}

fn default_mode() -> String {
    "long_poll".to_owned()
}

fn default_api_base() -> String {
    "https://api.telegram.org".to_owned()
}

impl TelegramConfig {
    fn load() -> Result<Self, ExtensionError> {
        let cfg: Self = config_or_default();
        if cfg.bot_token.trim().is_empty() {
            return Err(err_invalid("bot_token is required"));
        }
        Ok(cfg)
    }

    fn endpoint(&self, method: &str) -> String {
        let base = self.api_base_url.trim().trim_end_matches('/');
        let base = if base.is_empty() {
            "https://api.telegram.org"
        } else {
            base
        };
        format!("{base}/bot{}/{method}", self.bot_token.trim())
    }

    fn target_chats(&self, explicit: Option<&str>) -> Vec<String> {
        if let Some(id) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            return vec![id.to_owned()];
        }
        self.default_chat_ids
            .split([',', ';', '\n', ' '])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

struct TelegramBot;

impl ExtensionGuest for TelegramBot {
    fn health() -> Result<String, ExtensionError> {
        let cfg = TelegramConfig::load()?;
        let resp = HttpClient::new().get(&cfg.endpoint("getMe")).send()?;
        let body: Value = resp.json()?;
        if body.get("ok").and_then(Value::as_bool) != Some(true) {
            let desc = body
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("telegram getMe failed");
            return Err(err(ErrorCode::AuthRequired, desc));
        }
        let username = body
            .pointer("/result/username")
            .and_then(Value::as_str)
            .unwrap_or("telegram-bot");
        Ok(format!("@{username}"))
    }
}

impl BotGuest for TelegramBot {
    fn describe() -> Result<BotCapabilities, ExtensionError> {
        let cfg = TelegramConfig::load()?;
        let transport = if cfg.mode.eq_ignore_ascii_case("webhook") {
            TransportMode::Webhook
        } else {
            TransportMode::LongPoll
        };
        Ok(BotCapabilities {
            transport,
            supports_rich_text: true,
            supports_images: true,
            supports_actions: true,
            supports_menu_sync: true,
        })
    }

    fn send_message(msg: BotMessage) -> Result<Option<String>, ExtensionError> {
        let cfg = TelegramConfig::load()?;
        let targets = cfg.target_chats(msg.chat_id.as_deref());
        if targets.is_empty() {
            return Ok(None);
        }

        let (html, image) = render_html_and_image(&msg.blocks);
        let reply_markup = build_inline_keyboard(&msg.actions, msg.action_ttl_secs);
        let mut last_msg_id = None;

        for chat_id in targets {
            let sent_id = send_to_chat(
                &cfg,
                &chat_id,
                msg.reply_to.as_deref(),
                &html,
                image.as_ref(),
                reply_markup.as_ref(),
            )?;
            if sent_id.is_some() {
                last_msg_id = sent_id;
            }
        }
        Ok(last_msg_id)
    }

    fn sync_commands(commands: Vec<MenuCommand>) -> Result<(), ExtensionError> {
        let cfg = TelegramConfig::load()?;
        let tg_cmds: Vec<Value> = commands
            .into_iter()
            .map(|c| {
                json!({
                    "command": c.name.to_ascii_lowercase(),
                    "description": c.description,
                })
            })
            .collect();
        let payload = json!({ "commands": tg_cmds });
        let resp = HttpClient::new()
            .post(&cfg.endpoint("setMyCommands"))
            .json(&payload)
            .send()?;
        let body: Value = resp.json()?;
        if body.get("ok").and_then(Value::as_bool) != Some(true) {
            let desc = body
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("setMyCommands failed");
            return Err(err(ErrorCode::Network, desc));
        }
        Ok(())
    }

    fn on_webhook(req: WebhookRequest) -> Result<WebhookOutcome, ExtensionError> {
        let cfg = TelegramConfig::load()?;
        if !cfg.webhook_secret.trim().is_empty() {
            let provided = req
                .headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case("x-telegram-bot-api-secret-token"))
                .map(|h| h.value.as_str())
                .unwrap_or_default();
            if provided != cfg.webhook_secret.trim() {
                return Ok(WebhookOutcome {
                    status: 401,
                    headers: vec![],
                    body: b"unauthorized".to_vec(),
                    events: vec![],
                });
            }
        }

        let update: Value = serde_json::from_slice(&req.body)
            .map_err(|e| err_invalid(format!("invalid telegram webhook json: {e}")))?;
        let mut events = Vec::new();
        parse_update(&cfg, &update, &mut events);

        Ok(WebhookOutcome {
            status: 200,
            headers: vec![Header {
                name: "content-type".to_owned(),
                value: "application/json".to_owned(),
            }],
            body: br#"{"ok":true}"#.to_vec(),
            events,
        })
    }

    fn next_poll_request(cursor: Option<String>) -> Result<Option<HttpRequest>, ExtensionError> {
        let cfg = TelegramConfig::load()?;
        let mut url = format!(
            "{}?timeout=25&allowed_updates=%5B%22message%22%2C%22callback_query%22%5D",
            cfg.endpoint("getUpdates")
        );
        if let Some(offset) = cursor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str("&offset=");
            url.push_str(&url_encode(offset));
        }
        Ok(Some(HttpRequest {
            method: "GET".to_owned(),
            url,
            headers: vec![],
            body: None,
            timeout_ms: Some(35_000),
        }))
    }

    fn on_poll_response(resp: HttpResponse) -> Result<PollOutcome, ExtensionError> {
        let cfg = TelegramConfig::load()?;
        let parsed_body: Option<Value> = serde_json::from_slice(&resp.body).ok();
        let error_desc = |body: Option<&Value>| -> String {
            body.and_then(|v| v.get("description"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    let raw = String::from_utf8_lossy(&resp.body);
                    raw.chars().take(200).collect()
                })
        };

        if resp.status == 409 {
            let desc = error_desc(parsed_body.as_ref());
            if desc.to_ascii_lowercase().contains("webhook") {
                log_warn(format!(
                    "telegram getUpdates 409 (webhook active): {desc}; calling deleteWebhook"
                ));
                if let Err(err) = HttpClient::new()
                    .post(&cfg.endpoint("deleteWebhook"))
                    .json(&json!({ "drop_pending_updates": false }))
                    .send()
                {
                    log_warn(format!("telegram deleteWebhook failed: {}", err.message));
                }
                return Ok(PollOutcome {
                    next_cursor: None,
                    events: vec![],
                    retry_after_ms: Some(1_000),
                });
            }
            log_warn(format!("telegram getUpdates 409 conflict: {desc}"));
            return Ok(PollOutcome {
                next_cursor: None,
                events: vec![],
                retry_after_ms: Some(5_000),
            });
        }

        if resp.status == 429 {
            let retry_secs = parsed_body
                .as_ref()
                .and_then(|v| v.pointer("/parameters/retry_after"))
                .and_then(Value::as_u64)
                .unwrap_or(5)
                .clamp(1, 60);
            let desc = error_desc(parsed_body.as_ref());
            log_warn(format!(
                "telegram getUpdates 429 rate limited (retry_after={retry_secs}s): {desc}"
            ));
            return Ok(PollOutcome {
                next_cursor: None,
                events: vec![],
                retry_after_ms: Some((retry_secs * 1_000) as u32),
            });
        }

        if resp.status < 200 || resp.status >= 300 {
            let desc = error_desc(parsed_body.as_ref());
            log_warn(format!(
                "telegram getUpdates failed with HTTP {}: {desc}",
                resp.status
            ));
            return Ok(PollOutcome {
                next_cursor: None,
                events: vec![],
                retry_after_ms: Some(3_000),
            });
        }

        let body: Value = match parsed_body {
            Some(v) => v,
            None => serde_json::from_slice(&resp.body)
                .map_err(|e| err(ErrorCode::Internal, format!("invalid getUpdates json: {e}")))?,
        };
        if body.get("ok").and_then(Value::as_bool) != Some(true) {
            let desc = error_desc(Some(&body));
            log_warn(format!("telegram getUpdates returned ok=false: {desc}"));
            return Ok(PollOutcome {
                next_cursor: None,
                events: vec![],
                retry_after_ms: Some(5_000),
            });
        }

        let mut max_update_id: Option<i64> = None;
        let mut events = Vec::new();
        if let Some(list) = body.get("result").and_then(Value::as_array) {
            for update in list {
                if let Some(uid) = update.get("update_id").and_then(Value::as_i64) {
                    max_update_id = Some(max_update_id.map_or(uid, |prev| prev.max(uid)));
                }
                parse_update(&cfg, update, &mut events);
            }
        }

        Ok(PollOutcome {
            next_cursor: max_update_id.map(|id| (id + 1).to_string()),
            events,
            retry_after_ms: None,
        })
    }

    fn get_ws_connect_spec() -> Result<WsConnectSpec, ExtensionError> {
        Err(err(ErrorCode::Unsupported, "telegram does not use websocket"))
    }

    fn on_ws_frame(_frame: WsFrame) -> Result<WsReaction, ExtensionError> {
        Ok(WsReaction {
            outgoing: vec![],
            events: vec![],
            control: WsControl::Keep,
        })
    }

    fn on_ws_tick() -> Result<WsReaction, ExtensionError> {
        Ok(WsReaction {
            outgoing: vec![],
            events: vec![],
            control: WsControl::Keep,
        })
    }
}

fn parse_update(cfg: &TelegramConfig, update: &Value, events: &mut Vec<BotEvent>) {
    if let Some(cb) = update.get("callback_query") {
        if let Some(cb_id) = cb.get("id").and_then(Value::as_str) {
            let _ = HttpClient::new()
                .post(&cfg.endpoint("answerCallbackQuery"))
                .json(&json!({ "callback_query_id": cb_id }))
                .send();
        }
        let chat_id = cb
            .pointer("/message/chat/id")
            .and_then(json_id_to_string)
            .unwrap_or_default();
        let user_id = cb
            .pointer("/from/id")
            .and_then(json_id_to_string)
            .unwrap_or_default();
        let message_id = cb
            .pointer("/message/message_id")
            .and_then(json_id_to_string);
        let raw_data = cb
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let action_id = if let Some(key) = raw_data.strip_prefix("kv:") {
            host::kv_get(&format!("tg:cb:{key}"))
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or(raw_data)
        } else {
            raw_data
        };
        if !chat_id.is_empty() && !action_id.is_empty() {
            events.push(BotEvent::ActionTriggered(ActionEvent {
                chat_id,
                user_id,
                message_id,
                action_id,
            }));
        }
        return;
    }

    let Some(msg) = update.get("message") else {
        return;
    };
    let Some(text) = msg.get("text").and_then(Value::as_str) else {
        return;
    };
    let chat_id = msg
        .pointer("/chat/id")
        .and_then(json_id_to_string)
        .unwrap_or_default();
    if chat_id.is_empty() {
        return;
    }
    let user_id = msg
        .pointer("/from/id")
        .and_then(json_id_to_string)
        .unwrap_or_default();
    let user_name = msg
        .pointer("/from/username")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let message_id = msg.get("message_id").and_then(json_id_to_string);
    let reply_to = msg
        .pointer("/reply_to_message/message_id")
        .and_then(json_id_to_string);

    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix('/') {
        let mut parts = rest.splitn(2, char::is_whitespace);
        let cmd_raw = parts.next().unwrap_or_default();
        let cmd = cmd_raw.split('@').next().unwrap_or_default().to_owned();
        let args = parts.next().unwrap_or_default().trim().to_owned();
        if !cmd.is_empty() {
            events.push(BotEvent::CommandInvoked(CommandEvent {
                chat_id,
                user_id,
                user_name,
                message_id,
                command: cmd,
                args,
            }));
            return;
        }
    }

    events.push(BotEvent::TextReceived(TextEvent {
        chat_id,
        user_id,
        message_id,
        reply_to,
        text: trimmed.to_owned(),
    }));
}

fn send_to_chat(
    cfg: &TelegramConfig,
    chat_id: &str,
    reply_to: Option<&str>,
    html: &str,
    image: Option<&ImageSource>,
    reply_markup: Option<&Value>,
) -> Result<Option<String>, ExtensionError> {
    if let Some(img) = image
        && html.chars().count() <= 1024
    {
        match img {
            ImageSource::Asset(asset_id) => {
                if let Ok(asset) = host::read_media_asset(asset_id) {
                    if let Ok(msg_id) = send_photo_multipart(
                        cfg,
                        chat_id,
                        reply_to,
                        html,
                        &asset.mime_type,
                        &asset.bytes,
                        reply_markup,
                    ) {
                        return Ok(msg_id);
                    }
                }
            }
            ImageSource::Url(url) => {
                let mut payload = json!({
                    "chat_id": chat_id,
                    "photo": url,
                    "caption": html,
                    "parse_mode": "HTML",
                });
                attach_common_fields(&mut payload, reply_to, reply_markup);
                if let Ok(resp) = HttpClient::new()
                    .post(&cfg.endpoint("sendPhoto"))
                    .json(&payload)
                    .send()
                    && let Ok(v) = resp.json::<Value>()
                    && v.get("ok").and_then(Value::as_bool) == Some(true)
                {
                    return Ok(v.pointer("/result/message_id").and_then(json_id_to_string));
                }
            }
        }
    }

    let mut payload = json!({
        "chat_id": chat_id,
        "text": html,
        "parse_mode": "HTML",
        "disable_web_page_preview": true,
    });
    attach_common_fields(&mut payload, reply_to, reply_markup);
    let resp = HttpClient::new()
        .post(&cfg.endpoint("sendMessage"))
        .json(&payload)
        .send()?;
    let body: Value = resp.json()?;
    if body.get("ok").and_then(Value::as_bool) != Some(true) {
        let desc = body
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("telegram sendMessage failed");
        return Err(err(ErrorCode::Network, desc));
    }
    Ok(body
        .pointer("/result/message_id")
        .and_then(json_id_to_string))
}

fn attach_common_fields(payload: &mut Value, reply_to: Option<&str>, reply_markup: Option<&Value>) {
    if let Some(reply_id) = reply_to.and_then(|s| s.parse::<i64>().ok()) {
        payload["reply_to_message_id"] = json!(reply_id);
    }
    if let Some(markup) = reply_markup {
        payload["reply_markup"] = markup.clone();
    }
}

fn send_photo_multipart(
    cfg: &TelegramConfig,
    chat_id: &str,
    reply_to: Option<&str>,
    caption_html: &str,
    mime_type: &str,
    bytes: &[u8],
    reply_markup: Option<&Value>,
) -> Result<Option<String>, ExtensionError> {
    let boundary = format!("----CueTgBoundary{}", host::now_ms());
    let mut body = Vec::with_capacity(bytes.len() + 1024);

    push_form_field(&mut body, &boundary, "chat_id", chat_id);
    push_form_field(&mut body, &boundary, "caption", caption_html);
    push_form_field(&mut body, &boundary, "parse_mode", "HTML");
    if let Some(r) = reply_to {
        push_form_field(&mut body, &boundary, "reply_to_message_id", r);
    }
    if let Some(markup) = reply_markup {
        push_form_field(&mut body, &boundary, "reply_markup", &markup.to_string());
    }

    let ext = match mime_type {
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "jpg",
    };
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"photo\"; filename=\"cover.{ext}\"\r\nContent-Type: {mime_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

    let resp = host::http_fetch(&HttpRequest {
        method: "POST".to_owned(),
        url: cfg.endpoint("sendPhoto"),
        headers: vec![Header {
            name: "content-type".to_owned(),
            value: format!("multipart/form-data; boundary={boundary}"),
        }],
        body: Some(body),
        timeout_ms: Some(25_000),
    })?;
    let val: Value = serde_json::from_slice(&resp.body)
        .map_err(|e| err(ErrorCode::Internal, format!("invalid sendPhoto response: {e}")))?;
    if val.get("ok").and_then(Value::as_bool) != Some(true) {
        let desc = val
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("sendPhoto failed");
        return Err(err(ErrorCode::Network, desc));
    }
    Ok(val.pointer("/result/message_id").and_then(json_id_to_string))
}

fn push_form_field(buf: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    buf.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
    );
}

fn render_html_and_image(blocks: &[ContentBlock]) -> (String, Option<ImageSource>) {
    let mut lines = Vec::new();
    let mut first_image = None;
    for block in blocks {
        match block {
            ContentBlock::Heading(h) => {
                lines.push(format!("<b>{}</b>", escape_html(h)));
            }
            ContentBlock::Text(t) => {
                lines.push(escape_html(t));
            }
            ContentBlock::Kv(pairs) => {
                for (k, v) in pairs {
                    lines.push(format!("<b>{}</b>: {}", escape_html(k), escape_html(v)));
                }
            }
            ContentBlock::Image(src) => {
                if first_image.is_none() {
                    first_image = Some(src.clone());
                }
            }
            ContentBlock::Divider => {
                lines.push("──────────".to_owned());
            }
        }
    }
    (lines.join("\n"), first_image)
}

fn build_inline_keyboard(
    actions: &[cue_extension_sdk::BotAction],
    ttl_secs: Option<u32>,
) -> Option<Value> {
    if actions.is_empty() {
        return None;
    }
    let ttl_ms = u64::from(ttl_secs.unwrap_or(86_400)) * 1_000;
    let mut rows = Vec::new();
    for action in actions {
        let btn = match &action.kind {
            ActionKind::Url(url) => json!({
                "text": action.label,
                "url": url,
            }),
            ActionKind::Callback => {
                let data = if action.id.len() <= 64 {
                    action.id.clone()
                } else {
                    let short = format!("{}", host::now_ms());
                    let _ = host::kv_set_ttl(
                        &format!("tg:cb:{short}"),
                        action.id.as_bytes(),
                        ttl_ms,
                    );
                    format!("kv:{short}")
                };
                json!({
                    "text": action.label,
                    "callback_data": data,
                })
            }
        };
        rows.push(vec![btn]);
    }
    Some(json!({ "inline_keyboard": rows }))
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn json_id_to_string(v: &Value) -> Option<String> {
    v.as_i64()
        .map(|n| n.to_string())
        .or_else(|| v.as_str().map(str::to_owned))
}

export_extension!(TelegramBot);

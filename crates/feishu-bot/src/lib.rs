mod frame;

use cue_extension_sdk::{
    ActionEvent, ActionKind, ActionStyle, BotAction, BotCapabilities, BotEvent, BotGuest,
    BotMessage, CommandEvent, ContentBlock, ExtensionGuest, ImageSource, MenuCommand, PollOutcome,
    TextEvent, TransportMode, WebhookOutcome, WebhookRequest, WsConnectSpec, WsControl, WsFrame,
    WsReaction, export_extension,
    prelude::*,
};
use serde::Deserialize;
use serde_json::{Value, json};

use self::frame::{PbFrame, PbHeader};

const METHOD_CONTROL: i32 = 0;
const METHOD_DATA: i32 = 1;

#[derive(Debug, Default, Deserialize)]
struct FeishuConfig {
    #[serde(default)]
    app_id: String,
    #[serde(default)]
    app_secret: String,
    #[serde(default = "default_mode")]
    mode: String,
    #[serde(default)]
    default_chat_ids: String,
    #[serde(default)]
    verification_token: String,
    #[serde(default = "default_api_base")]
    api_base_url: String,
}

fn default_mode() -> String {
    "websocket".to_owned()
}

fn default_api_base() -> String {
    "https://open.feishu.cn".to_owned()
}

impl FeishuConfig {
    fn load() -> Result<Self, ExtensionError> {
        let cfg: Self = config_or_default();
        if cfg.app_id.trim().is_empty() || cfg.app_secret.trim().is_empty() {
            return Err(err_invalid("app_id and app_secret are required"));
        }
        Ok(cfg)
    }

    fn base(&self) -> &str {
        let base = self.api_base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            "https://open.feishu.cn"
        } else {
            base
        }
    }

    fn target_ids(&self, explicit: Option<&str>) -> Vec<String> {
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

struct FeishuBot;

impl ExtensionGuest for FeishuBot {
    fn health() -> Result<String, ExtensionError> {
        let cfg = FeishuConfig::load()?;
        let _token = get_tenant_access_token(&cfg)?;
        Ok(format!("feishu:{}", cfg.app_id.trim()))
    }
}

impl BotGuest for FeishuBot {
    fn describe() -> Result<BotCapabilities, ExtensionError> {
        let cfg = FeishuConfig::load()?;
        let transport = if cfg.mode.eq_ignore_ascii_case("webhook") {
            TransportMode::Webhook
        } else {
            TransportMode::Websocket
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
        let cfg = FeishuConfig::load()?;
        let targets = cfg.target_ids(msg.chat_id.as_deref());
        if targets.is_empty() {
            return Ok(None);
        }
        let token = get_tenant_access_token(&cfg)?;
        let card = build_interactive_card(&cfg, &token, &msg.blocks, &msg.actions);
        let content = card.to_string();

        let mut last_id = None;
        for target in targets {
            let id_type = detect_receive_id_type(&target);
            let url = format!(
                "{}/open-apis/im/v1/messages?receive_id_type={id_type}",
                cfg.base()
            );
            let payload = json!({
                "receive_id": target,
                "msg_type": "interactive",
                "content": content,
            });
            let resp = HttpClient::new()
                .post(&url)
                .header("authorization", format!("Bearer {token}"))
                .json(&payload)
                .send()?;
            let body: Value = resp.json()?;
            if body.get("code").and_then(Value::as_i64) != Some(0) {
                let err_msg = body
                    .get("msg")
                    .and_then(Value::as_str)
                    .unwrap_or("feishu send message failed");
                return Err(err(ErrorCode::Network, err_msg));
            }
            if let Some(mid) = body.pointer("/data/message_id").and_then(Value::as_str) {
                last_id = Some(mid.to_owned());
            }
        }
        Ok(last_id)
    }

    fn sync_commands(commands: Vec<MenuCommand>) -> Result<(), ExtensionError> {
        let serialized = serde_json::to_vec(
            &commands
                .into_iter()
                .map(|c| json!({ "name": c.name, "description": c.description }))
                .collect::<Vec<_>>(),
        )
        .unwrap_or_default();
        let _ = host::kv_set("feishu:commands", &serialized);
        Ok(())
    }

    fn on_webhook(req: WebhookRequest) -> Result<WebhookOutcome, ExtensionError> {
        let cfg = FeishuConfig::load()?;
        let payload: Value = serde_json::from_slice(&req.body)
            .map_err(|e| err_invalid(format!("invalid feishu webhook json: {e}")))?;

        // URL verification challenge handshake
        if payload.get("type").and_then(Value::as_str) == Some("url_verification") {
            let challenge = payload
                .get("challenge")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let resp_body = json!({ "challenge": challenge }).to_string().into_bytes();
            return Ok(WebhookOutcome {
                status: 200,
                headers: vec![Header {
                    name: "content-type".to_owned(),
                    value: "application/json".to_owned(),
                }],
                body: resp_body,
                events: vec![],
            });
        }

        if !cfg.verification_token.trim().is_empty() {
            let token = payload
                .pointer("/header/token")
                .or_else(|| payload.get("token"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if token != cfg.verification_token.trim() {
                return Ok(WebhookOutcome {
                    status: 401,
                    headers: vec![],
                    body: b"unauthorized".to_vec(),
                    events: vec![],
                });
            }
        }

        let mut events = Vec::new();
        parse_feishu_event(&payload, &mut events);

        Ok(WebhookOutcome {
            status: 200,
            headers: vec![Header {
                name: "content-type".to_owned(),
                value: "application/json".to_owned(),
            }],
            body: br#"{"code":0}"#.to_vec(),
            events,
        })
    }

    fn next_poll_request(_cursor: Option<String>) -> Result<Option<HttpRequest>, ExtensionError> {
        Ok(None)
    }

    fn on_poll_response(_resp: HttpResponse) -> Result<PollOutcome, ExtensionError> {
        Ok(PollOutcome {
            next_cursor: None,
            events: vec![],
            retry_after_ms: None,
        })
    }

    fn get_ws_connect_spec() -> Result<WsConnectSpec, ExtensionError> {
        let cfg = FeishuConfig::load()?;
        let url = format!("{}/callback/ws/endpoint", cfg.base());
        let resp = HttpClient::new()
            .post(&url)
            .header("locale", "zh")
            .json(&json!({
                "AppID": cfg.app_id.trim(),
                "AppSecret": cfg.app_secret.trim(),
            }))
            .send()?;
        let body: Value = resp.json()?;
        if body.get("code").and_then(Value::as_i64) != Some(0) {
            let msg = body
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("feishu ws endpoint request failed");
            return Err(err(ErrorCode::Network, msg));
        }
        let ws_url = body
            .pointer("/data/URL")
            .and_then(Value::as_str)
            .ok_or_else(|| err(ErrorCode::Internal, "missing data.URL in feishu ws endpoint"))?
            .to_owned();
        let ping_secs = body
            .pointer("/data/ClientConfig/PingInterval")
            .and_then(Value::as_u64)
            .unwrap_or(120);

        if let Some(service_id) = extract_query_param(&ws_url, "service_id") {
            let _ = host::kv_set("feishu:service_id", service_id.as_bytes());
        }

        Ok(WsConnectSpec {
            url: ws_url,
            headers: vec![],
            heartbeat_ms: Some((ping_secs.clamp(15, 300) * 1_000) as u32),
        })
    }

    fn on_ws_frame(ws_frame: WsFrame) -> Result<WsReaction, ExtensionError> {
        let WsFrame::Binary(bytes) = ws_frame else {
            return Ok(WsReaction {
                outgoing: vec![],
                events: vec![],
                control: WsControl::Keep,
            });
        };

        let pb = PbFrame::decode(&bytes)
            .map_err(|e| err(ErrorCode::Internal, format!("invalid feishu pb frame: {e}")))?;

        let frame_type = pb.header("type").unwrap_or_default();
        if pb.method == METHOD_CONTROL {
            return Ok(WsReaction {
                outgoing: vec![],
                events: vec![],
                control: WsControl::Keep,
            });
        }

        if pb.method == METHOD_DATA {
            // Immediately build ACK frame required within 3s by Feishu gateway.
            let mut ack = pb.clone();
            ack.payload = br#"{"code":200}"#.to_vec();
            let outgoing = vec![WsFrame::Binary(ack.encode())];

            let mut events = Vec::new();
            if (frame_type == "event" || frame_type == "card")
                && let Ok(val) = serde_json::from_slice::<Value>(&pb.payload)
            {
                parse_feishu_event(&val, &mut events);
            }

            return Ok(WsReaction {
                outgoing,
                events,
                control: WsControl::Keep,
            });
        }

        Ok(WsReaction {
            outgoing: vec![],
            events: vec![],
            control: WsControl::Keep,
        })
    }

    fn on_ws_tick() -> Result<WsReaction, ExtensionError> {
        let service_id: i32 = host::kv_get("feishu:service_id")
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let ping = PbFrame {
            seq_id: 0,
            log_id: 0,
            service: service_id,
            method: METHOD_CONTROL,
            headers: vec![PbHeader {
                key: "type".to_owned(),
                value: "ping".to_owned(),
            }],
            payload_encoding: String::new(),
            payload_type: String::new(),
            payload: Vec::new(),
            log_id_new: String::new(),
        };
        Ok(WsReaction {
            outgoing: vec![WsFrame::Binary(ping.encode())],
            events: vec![],
            control: WsControl::Keep,
        })
    }
}

fn get_tenant_access_token(cfg: &FeishuConfig) -> Result<String, ExtensionError> {
    if let Some(bytes) = host::kv_get("feishu:tenant_token")
        && let Ok(tok) = String::from_utf8(bytes)
        && !tok.is_empty()
    {
        return Ok(tok);
    }

    let url = format!("{}/open-apis/auth/v3/tenant_access_token/internal", cfg.base());
    let resp = HttpClient::new()
        .post(&url)
        .json(&json!({
            "app_id": cfg.app_id.trim(),
            "app_secret": cfg.app_secret.trim(),
        }))
        .send()?;
    let body: Value = resp.json()?;
    if body.get("code").and_then(Value::as_i64) != Some(0) {
        let msg = body
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("feishu auth failed");
        return Err(err(ErrorCode::AuthRequired, msg));
    }
    let token = body
        .get("tenant_access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| err(ErrorCode::Internal, "missing tenant_access_token"))?
        .to_owned();
    let expire_secs = body.get("expire").and_then(Value::as_u64).unwrap_or(7200);
    let ttl_ms = expire_secs.saturating_sub(120).max(60) * 1_000;
    let _ = host::kv_set_ttl("feishu:tenant_token", token.as_bytes(), ttl_ms);
    Ok(token)
}

fn upload_image_asset(cfg: &FeishuConfig, token: &str, asset_id: &str) -> Option<String> {
    let cache_key = format!("feishu:img:{asset_id}");
    if let Some(bytes) = host::kv_get(&cache_key)
        && let Ok(key) = String::from_utf8(bytes)
        && !key.is_empty()
    {
        return Some(key);
    }
    let asset = host::read_media_asset(asset_id).ok()?;
    let boundary = format!("----CueFeishuBoundary{}", host::now_ms());
    let mut body = Vec::with_capacity(asset.bytes.len() + 512);

    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"image_type\"\r\n\r\nmessage\r\n",
    );
    let ext = match asset.mime_type.as_str() {
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "jpg",
    };
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"image\"; filename=\"cover.{ext}\"\r\nContent-Type: {}\r\n\r\n",
            asset.mime_type
        )
        .as_bytes(),
    );
    body.extend_from_slice(&asset.bytes);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

    let resp = host::http_fetch(&HttpRequest {
        method: "POST".to_owned(),
        url: format!("{}/open-apis/im/v1/images", cfg.base()),
        headers: vec![
            Header {
                name: "authorization".to_owned(),
                value: format!("Bearer {token}"),
            },
            Header {
                name: "content-type".to_owned(),
                value: format!("multipart/form-data; boundary={boundary}"),
            },
        ],
        body: Some(body),
        timeout_ms: Some(25_000),
    })
    .ok()?;
    let val: Value = serde_json::from_slice(&resp.body).ok()?;
    if val.get("code").and_then(Value::as_i64) != Some(0) {
        return None;
    }
    let image_key = val.pointer("/data/image_key").and_then(Value::as_str)?.to_owned();
    let _ = host::kv_set_ttl(&cache_key, image_key.as_bytes(), 7 * 86_400 * 1_000);
    Some(image_key)
}

fn build_interactive_card(
    cfg: &FeishuConfig,
    token: &str,
    blocks: &[ContentBlock],
    actions: &[BotAction],
) -> Value {
    let mut header_title = String::new();
    let mut elements: Vec<Value> = Vec::new();
    let mut has_danger = actions.iter().any(|a| a.style == ActionStyle::Danger);

    for block in blocks {
        match block {
            ContentBlock::Heading(h) => {
                if header_title.is_empty() {
                    header_title = h.clone();
                } else {
                    elements.push(json!({
                        "tag": "div",
                        "text": { "tag": "lark_md", "content": format!("**{h}**") }
                    }));
                }
            }
            ContentBlock::Text(t) => {
                elements.push(json!({
                    "tag": "div",
                    "text": { "tag": "lark_md", "content": t }
                }));
            }
            ContentBlock::Kv(pairs) => {
                let md = pairs
                    .iter()
                    .map(|(k, v)| format!("**{k}**: {v}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !md.is_empty() {
                    elements.push(json!({
                        "tag": "div",
                        "text": { "tag": "lark_md", "content": md }
                    }));
                }
            }
            ContentBlock::Image(src) => {
                if let ImageSource::Asset(asset_id) = src
                    && let Some(img_key) = upload_image_asset(cfg, token, asset_id)
                {
                    elements.push(json!({
                        "tag": "img",
                        "img_key": img_key,
                        "mode": "fit_horizontal",
                        "alt": { "tag": "plain_text", "content": "Cover" }
                    }));
                }
            }
            ContentBlock::Divider => {
                elements.push(json!({ "tag": "hr" }));
            }
        }
    }

    if !actions.is_empty() {
        let mut buttons = Vec::new();
        for action in actions {
            let btn_type = match action.style {
                ActionStyle::Primary => "primary",
                ActionStyle::Danger => {
                    has_danger = true;
                    "danger"
                }
                ActionStyle::Default => "default",
            };
            let btn = match &action.kind {
                ActionKind::Url(url) => json!({
                    "tag": "button",
                    "text": { "tag": "plain_text", "content": action.label },
                    "type": btn_type,
                    "multi_url": {
                        "url": url,
                        "pc_url": url,
                        "android_url": url,
                        "ios_url": url
                    }
                }),
                ActionKind::Callback => json!({
                    "tag": "button",
                    "text": { "tag": "plain_text", "content": action.label },
                    "type": btn_type,
                    "value": { "action_id": action.id }
                }),
            };
            buttons.push(btn);
        }
        elements.push(json!({
            "tag": "action",
            "actions": buttons
        }));
    }

    let mut card = json!({
        "config": { "wide_screen_mode": true },
        "elements": elements,
    });
    if !header_title.is_empty() {
        card["header"] = json!({
            "template": if has_danger { "red" } else { "blue" },
            "title": { "tag": "plain_text", "content": header_title }
        });
    }
    card
}

fn parse_feishu_event(payload: &Value, events: &mut Vec<BotEvent>) {
    let event_type = payload
        .pointer("/header/event_type")
        .and_then(Value::as_str)
        .unwrap_or_default();

    if event_type == "card.action.trigger" {
        let action_id = payload
            .pointer("/event/action/value/action_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let chat_id = payload
            .pointer("/event/context/open_chat_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let user_id = payload
            .pointer("/event/operator/open_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let message_id = payload
            .pointer("/event/context/open_message_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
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

    if event_type != "im.message.receive_v1" {
        return;
    }

    let chat_id = payload
        .pointer("/event/message/chat_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if chat_id.is_empty() {
        return;
    }
    let user_id = payload
        .pointer("/event/sender/sender_id/open_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let message_id = payload
        .pointer("/event/message/message_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let reply_to = payload
        .pointer("/event/message/parent_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let content_raw = payload
        .pointer("/event/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let text = serde_json::from_str::<Value>(content_raw)
        .ok()
        .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();

    let cleaned = strip_feishu_mentions(&text);
    if cleaned.is_empty() {
        return;
    }

    if let Some(rest) = cleaned.strip_prefix('/') {
        let mut parts = rest.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or_default().trim().to_owned();
        let args = parts.next().unwrap_or_default().trim().to_owned();
        if !cmd.is_empty() {
            events.push(BotEvent::CommandInvoked(CommandEvent {
                chat_id,
                user_id,
                user_name: None,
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
        text: cleaned,
    }));
}

fn strip_feishu_mentions(raw: &str) -> String {
    let mut parts = Vec::new();
    for token in raw.split_whitespace() {
        if token.starts_with("@_user_") {
            continue;
        }
        parts.push(token);
    }
    parts.join(" ")
}

fn detect_receive_id_type(id: &str) -> &'static str {
    if id.starts_with("ou_") {
        "open_id"
    } else if id.starts_with("on_") {
        "union_id"
    } else {
        "chat_id"
    }
}

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let (_, query) = url.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.to_owned());
        }
    }
    None
}

export_extension!(FeishuBot);

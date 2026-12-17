use cue_extension_sdk::{
    export_extension, prelude::*, ExtensionGuest, ProvidedProxy, ProxyProviderGuest,
};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
struct MihomoConfig {
    #[serde(default)]
    host: String,
    #[serde(default)]
    scheme: String,
    #[serde(default)]
    config_yaml: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ListenerUser {
    username: String,
    password: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ParsedListener {
    name: String,
    kind: String,
    listen: String,
    port: Option<u16>,
    users: Vec<ListenerUser>,
}

struct MihomoExtension;

impl ExtensionGuest for MihomoExtension {
    fn health() -> Result<String, ExtensionError> {
        let cfg = load_config()?;
        let proxies = extract_proxies(&cfg)?;
        Ok(format!("ok ({} proxies)", proxies.len()))
    }
}

impl ProxyProviderGuest for MihomoExtension {
    fn list_proxies() -> Result<Vec<ProvidedProxy>, ExtensionError> {
        let cfg = load_config()?;
        extract_proxies(&cfg)
    }
}

export_extension!(MihomoExtension);

fn load_config() -> Result<MihomoConfig, ExtensionError> {
    let raw = host::get_config();
    if raw.trim().is_empty() {
        return Ok(MihomoConfig::default());
    }
    serde_json::from_str(&raw).map_err(|e| err_invalid(format!("invalid config JSON: {e}")))
}

fn extract_proxies(cfg: &MihomoConfig) -> Result<Vec<ProvidedProxy>, ExtensionError> {
    let default_scheme = match cfg.scheme.trim().to_ascii_lowercase().as_str() {
        "socks5" => "socks5",
        "http" => "http",
        _ => "socks5h",
    };
    let host_override = cfg.host.trim();

    let (listeners, fallback_port, fallback_kind, top_auth) = parse_mihomo_yaml(&cfg.config_yaml);

    let mut effective_listeners: Vec<ParsedListener> = listeners
        .into_iter()
        .filter(|l| l.port.is_some() && matches!(l.kind.as_str(), "mixed" | "socks" | "http" | ""))
        .collect();

    if effective_listeners.is_empty() {
        if let Some(port) = fallback_port {
            effective_listeners.push(ParsedListener {
                name: "default".to_owned(),
                kind: fallback_kind,
                listen: "127.0.0.1".to_owned(),
                port: Some(port),
                users: top_auth,
            });
        }
    }

    let multi_listener = effective_listeners.len() > 1;
    let mut out = Vec::new();
    let mut seen_keys = std::collections::HashSet::new();

    for (idx, listener) in effective_listeners.into_iter().enumerate() {
        let Some(port) = listener.port else {
            continue;
        };
        let scheme = match listener.kind.as_str() {
            "http" => "http",
            _ => default_scheme,
        };
        let host = resolve_connect_host(&listener.listen, host_override);
        let listener_label = if listener.name.is_empty() {
            format!("listener-{}", idx + 1)
        } else {
            listener.name.clone()
        };

        if listener.users.is_empty() {
            let key = sanitize_key(&listener_label);
            if seen_keys.insert(key.clone()) {
                out.push(ProvidedProxy {
                    key,
                    name: listener_label.clone(),
                    proxy_url: format!("{scheme}://{host}:{port}"),
                    group: Some(listener_label),
                });
            }
        } else {
            for user in listener.users {
                let uname = user.username.trim();
                if uname.is_empty() {
                    continue;
                }
                let raw_key = if multi_listener {
                    format!("{listener_label}_{uname}")
                } else {
                    uname.to_owned()
                };
                let key = sanitize_key(&raw_key);
                if !seen_keys.insert(key.clone()) {
                    continue;
                }
                let auth_part = if user.password.is_empty() {
                    url_encode(uname)
                } else {
                    format!("{}:{}", url_encode(uname), url_encode(&user.password))
                };
                let display = if multi_listener {
                    format!("{listener_label} / {uname}")
                } else {
                    uname.to_owned()
                };
                out.push(ProvidedProxy {
                    key,
                    name: display,
                    proxy_url: format!("{scheme}://{auth_part}@{host}:{port}"),
                    group: Some(listener_label.clone()),
                });
            }
        }
    }

    Ok(out)
}

fn resolve_connect_host(listen: &str, host_override: &str) -> String {
    let trimmed = listen.trim().trim_matches(|c| c == '[' || c == ']');
    let is_wildcard =
        trimmed.is_empty() || trimmed == "0.0.0.0" || trimmed == "::" || trimmed == "*";
    let chosen = if !host_override.is_empty() && (is_wildcard || host_override != "127.0.0.1") {
        host_override
    } else if !is_wildcard {
        trimmed
    } else {
        "127.0.0.1"
    };
    if chosen.contains(':') && !chosen.starts_with('[') {
        format!("[{chosen}]")
    } else {
        chosen.to_owned()
    }
}

fn sanitize_key(raw: &str) -> String {
    let s: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        "node".to_owned()
    } else {
        s
    }
}

/// Lightweight Mihomo YAML extractor for `listeners` (including `users`),
/// top-level `mixed-port` / `socks-port` / `port`, and `authentication`.
fn parse_mihomo_yaml(yaml: &str) -> (Vec<ParsedListener>, Option<u16>, String, Vec<ListenerUser>) {
    let mut listeners: Vec<ParsedListener> = Vec::new();
    let mut top_auth: Vec<ListenerUser> = Vec::new();
    let mut mixed_port: Option<u16> = None;
    let mut socks_port: Option<u16> = None;
    let mut http_port: Option<u16> = None;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Root,
        Listeners { indent: usize },
        Users { indent: usize },
        Authentication { indent: usize },
    }

    let mut section = Section::Root;

    for raw_line in yaml.lines() {
        let line = strip_yaml_comment(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();

        // Exit nested sections when indentation returns to or above parent level.
        match section {
            Section::Users { indent: u_indent } if indent <= u_indent => {
                section = if indent == 0 {
                    Section::Root
                } else {
                    Section::Listeners { indent: 0 }
                };
            }
            Section::Listeners { indent: l_indent } if indent <= l_indent && !trimmed.starts_with('-') => {
                section = Section::Root;
            }
            Section::Authentication { indent: a_indent }
                if indent <= a_indent && !trimmed.starts_with('-') =>
            {
                section = Section::Root;
            }
            _ => {}
        }

        if indent == 0 && !trimmed.starts_with('-') {
            if let Some((k, v)) = split_kv(trimmed) {
                match k {
                    "listeners" => {
                        section = Section::Listeners { indent: 0 };
                    }
                    "authentication" => {
                        section = Section::Authentication { indent: 0 };
                    }
                    "mixed-port" => mixed_port = v.parse::<u16>().ok(),
                    "socks-port" => socks_port = v.parse::<u16>().ok(),
                    "port" => http_port = v.parse::<u16>().ok(),
                    _ => {
                        section = Section::Root;
                    }
                }
            }
            continue;
        }

        match section {
            Section::Root => {}
            Section::Authentication { .. } => {
                if let Some(item) = trimmed.strip_prefix('-') {
                    let val = unquote(item.trim());
                    if let Some((u, p)) = val.split_once(':') {
                        top_auth.push(ListenerUser {
                            username: u.trim().to_owned(),
                            password: p.to_owned(),
                        });
                    }
                }
            }
            Section::Listeners { .. } => {
                if let Some(rest) = trimmed.strip_prefix('-') {
                    let rest = rest.trim();
                    let mut listener = ParsedListener::default();
                    if rest.starts_with('{') && rest.ends_with('}') {
                        apply_inline_listener(&mut listener, &rest[1..rest.len() - 1]);
                    } else if let Some((k, v)) = split_kv(rest) {
                        apply_listener_kv(&mut listener, k, v);
                    }
                    listeners.push(listener);
                } else if let Some((k, v)) = split_kv(trimmed) {
                    if k == "users" {
                        section = Section::Users { indent };
                    } else if let Some(current) = listeners.last_mut() {
                        apply_listener_kv(current, k, v);
                    }
                }
            }
            Section::Users { .. } => {
                let Some(current) = listeners.last_mut() else {
                    continue;
                };
                if let Some(rest) = trimmed.strip_prefix('-') {
                    let rest = rest.trim();
                    let mut user = ListenerUser::default();
                    if rest.starts_with('{') && rest.ends_with('}') {
                        for pair in split_flow_pairs(&rest[1..rest.len() - 1]) {
                            if let Some((k, v)) = split_kv(pair) {
                                apply_user_kv(&mut user, k, v);
                            }
                        }
                    } else if let Some((k, v)) = split_kv(rest) {
                        apply_user_kv(&mut user, k, v);
                    }
                    current.users.push(user);
                } else if let Some((k, v)) = split_kv(trimmed) {
                    if let Some(user) = current.users.last_mut() {
                        apply_user_kv(user, k, v);
                    }
                }
            }
        }
    }

    let (fallback_port, fallback_kind) = if let Some(p) = mixed_port {
        (Some(p), "mixed".to_owned())
    } else if let Some(p) = socks_port {
        (Some(p), "socks".to_owned())
    } else if let Some(p) = http_port {
        (Some(p), "http".to_owned())
    } else {
        (None, String::new())
    };

    (listeners, fallback_port, fallback_kind, top_auth)
}

fn apply_inline_listener(listener: &mut ParsedListener, body: &str) {
    for pair in split_flow_pairs(body) {
        if let Some((k, v)) = split_kv(pair) {
            apply_listener_kv(listener, k, v);
        }
    }
}

fn apply_listener_kv(listener: &mut ParsedListener, key: &str, val: &str) {
    match key {
        "name" => listener.name = val.to_owned(),
        "type" => listener.kind = val.to_ascii_lowercase(),
        "listen" => listener.listen = val.to_owned(),
        "port" => listener.port = val.parse::<u16>().ok(),
        _ => {}
    }
}

fn apply_user_kv(user: &mut ListenerUser, key: &str, val: &str) {
    match key {
        "username" => user.username = val.to_owned(),
        "password" => user.password = val.to_owned(),
        _ => {}
    }
}

fn split_kv(s: &str) -> Option<(&str, &str)> {
    let (k, v) = s.split_once(':')?;
    let key = k.trim();
    if key.is_empty() {
        return None;
    }
    Some((key, unquote(v.trim())))
}

fn unquote(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double => {
                if i == 0 || bytes[i - 1].is_ascii_whitespace() {
                    return &line[..i];
                }
            }
            _ => {}
        }
    }
    line
}

fn split_flow_pairs(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    for (i, b) in s.bytes().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b',' if !in_single && !in_double => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if start <= s.len() {
        let tail = s[start..].trim();
        if !tail.is_empty() {
            parts.push(tail);
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_listeners_with_block_and_inline_users() {
        let yaml = r#"
listeners:
  - name: cue-in
    type: mixed
    listen: 0.0.0.0
    port: 10808
    users:
      - username: jp
        password: "p@ss#1"
      - { username: hk, password: secret }
      - { username: us, password: 'my,pass' }
rules:
  - IN-USER,jp,JP
"#;
        let cfg = MihomoConfig {
            host: "192.168.1.5".to_owned(),
            scheme: "socks5h".to_owned(),
            config_yaml: yaml.to_owned(),
        };
        let proxies = extract_proxies(&cfg).unwrap();
        assert_eq!(proxies.len(), 3);
        assert_eq!(proxies[0].key, "jp");
        assert_eq!(proxies[0].proxy_url, "socks5h://jp:p%40ss%231@192.168.1.5:10808");
        assert_eq!(proxies[1].key, "hk");
        assert_eq!(proxies[1].proxy_url, "socks5h://hk:secret@192.168.1.5:10808");
        assert_eq!(proxies[2].key, "us");
        assert_eq!(proxies[2].proxy_url, "socks5h://us:my%2Cpass@192.168.1.5:10808");
    }

    #[test]
    fn falls_back_to_mixed_port_and_authentication() {
        let yaml = r#"
mixed-port: 7890
authentication:
  - "auto:token123"
  - "sg:token456"
"#;
        let cfg = MihomoConfig {
            host: "127.0.0.1".to_owned(),
            scheme: "socks5h".to_owned(),
            config_yaml: yaml.to_owned(),
        };
        let proxies = extract_proxies(&cfg).unwrap();
        assert_eq!(proxies.len(), 2);
        assert_eq!(proxies[0].key, "auto");
        assert_eq!(proxies[0].proxy_url, "socks5h://auto:token123@127.0.0.1:7890");
        assert_eq!(proxies[1].key, "sg");
        assert_eq!(proxies[1].proxy_url, "socks5h://sg:token456@127.0.0.1:7890");
    }
}

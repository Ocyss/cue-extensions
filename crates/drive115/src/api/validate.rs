//! Live JSON Schema validation & dynamic reconcile ETA calculation (`POST /config/validate`).

use std::collections::BTreeMap;

use cue_extension_sdk::{
    RouteRequest, RouteResponse,
    prelude::{ExtensionError, Header},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{
    AuthMode, DEFAULT_RECONCILE_INTERVAL_MIN, DEFAULT_RECONCILE_PAGES_PER_BATCH, Drive115Config,
    WatchMode, extract_uid_from_cookie, normalize_cookie,
};

#[derive(Debug, Default, Deserialize)]
pub struct InstanceProjectionStats {
    #[serde(default)]
    pub projection_count: u64,
    #[serde(default)]
    pub total_files: u64,
    #[serde(default)]
    #[allow(dead_code)]
    pub total_dirs: u64,
    #[serde(default)]
    pub partition_count: u64,
    #[serde(default)]
    pub partition_pages: Vec<u64>,
    #[serde(default)]
    pub estimated_pages: u64,
}

#[derive(Debug, Default, Serialize)]
struct LiveFieldFeedback {
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description_args: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_args: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    severity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    badge: Option<String>,
}

#[derive(Debug, Serialize)]
struct LiveValidateResponse {
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_args: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    severity: Option<String>,
    fields: BTreeMap<String, LiveFieldFeedback>,
}

pub fn handle_validate(req: &RouteRequest, current_cfg: &Drive115Config) -> Result<RouteResponse, ExtensionError> {
    let payload: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
    let config_val = payload.get("config").unwrap_or(&payload);
    let candidate: Drive115Config =
        serde_json::from_value(config_val.clone()).unwrap_or_else(|_| current_cfg.clone());

    let stats = parse_instance_stats(&req.headers);
    let resp = evaluate_config(&candidate, &stats);

    let body = serde_json::to_vec(&resp).unwrap_or_else(|_| b"{}".to_vec());
    Ok(RouteResponse {
        status: 200,
        headers: vec![Header {
            name: "content-type".to_owned(),
            value: "application/json".to_owned(),
        }],
        body,
    })
}

fn parse_instance_stats(headers: &[Header]) -> InstanceProjectionStats {
    headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("x-cue-instance-stats"))
        .and_then(|h| serde_json::from_str::<InstanceProjectionStats>(&h.value).ok())
        .unwrap_or_default()
}

fn evaluate_config(cfg: &Drive115Config, stats: &InstanceProjectionStats) -> LiveValidateResponse {
    let mut fields: BTreeMap<String, LiveFieldFeedback> = BTreeMap::new();
    let auth_mode = cfg.auth_mode_enum();
    let watch_mode = cfg.watch_mode_enum();

    // 1. Live credential validation (non-network, instant feedback).
    match auth_mode {
        AuthMode::ManualCookie => {
            if !cfg.cookie.trim().is_empty() {
                if let Some(norm) = normalize_cookie(&cfg.cookie) {
                    let uid = extract_uid_from_cookie(&norm).unwrap_or_else(|| "115".to_owned());
                    let mut args = BTreeMap::new();
                    args.insert("uid".to_owned(), uid.clone());
                    fields.insert(
                        "cookie".to_owned(),
                        LiveFieldFeedback {
                            description_key: Some("validate.cookie_ok".to_owned()),
                            description_args: Some(args),
                            severity: Some("success".to_owned()),
                            badge: Some(format!("UID {uid}")),
                            ..Default::default()
                        },
                    );
                } else {
                    fields.insert(
                        "cookie".to_owned(),
                        LiveFieldFeedback {
                            error_key: Some("error.invalid_cookie".to_owned()),
                            severity: Some("error".to_owned()),
                            ..Default::default()
                        },
                    );
                }
            }
        }
        AuthMode::OpenOAuth => {
            if cfg.open_client_id.trim().is_empty() && cfg.open_refresh_token.trim().is_empty() {
                fields.insert(
                    "open_client_id".to_owned(),
                    LiveFieldFeedback {
                        description_key: Some("validate.open_appid_hint".to_owned()),
                        severity: Some("warning".to_owned()),
                        ..Default::default()
                    },
                );
            }
            if watch_mode == WatchMode::Life {
                fields.insert(
                    "watch_mode".to_owned(),
                    LiveFieldFeedback {
                        description_key: Some("validate.open_no_life".to_owned()),
                        severity: Some("info".to_owned()),
                        ..Default::default()
                    },
                );
            }
        }
        AuthMode::QrCookie => {
            if !cfg.cookie.trim().is_empty()
                && let Some(norm) = normalize_cookie(&cfg.cookie)
                && let Some(uid) = extract_uid_from_cookie(&norm)
            {
                let mut args = BTreeMap::new();
                args.insert("uid".to_owned(), uid.clone());
                fields.insert(
                    "cookie".to_owned(),
                    LiveFieldFeedback {
                        description_key: Some("validate.cookie_ok".to_owned()),
                        description_args: Some(args),
                        severity: Some("success".to_owned()),
                        badge: Some(format!("UID {uid}")),
                        ..Default::default()
                    },
                );
            }
        }
    }

    // 2. Partitioned flat reconcile ETA calculation.
    let interval_min = cfg.reconcile_interval_min;
    let pages_per_batch = cfg.reconcile_pages_per_batch.clamp(1, 50) as u64;

    if interval_min == 0 {
        fields.insert(
            "reconcile_interval_min".to_owned(),
            LiveFieldFeedback {
                description_key: Some(if auth_mode.is_open() {
                    "validate.reconcile_off_open".to_owned()
                } else {
                    "validate.reconcile_off".to_owned()
                }),
                severity: Some(if auth_mode.is_open() {
                    "warning".to_owned()
                } else {
                    "info".to_owned()
                }),
                badge: Some("OFF".to_owned()),
                ..Default::default()
            },
        );
    } else {
        let total_batches = estimate_total_batches(stats, pages_per_batch);
        let eta_minutes = total_batches.saturating_mul(interval_min);
        let recommended_daily_min = (1440u64 / total_batches.max(1)).clamp(5, 1440);
        let eta_text = format_duration_minutes(eta_minutes);

        if stats.projection_count > 0 && (stats.total_files > 0 || stats.partition_count > 0) {
            let mut args = BTreeMap::new();
            args.insert("projections".to_owned(), stats.projection_count.to_string());
            args.insert("partitions".to_owned(), stats.partition_count.max(1).to_string());
            args.insert("files".to_owned(), stats.total_files.to_string());
            args.insert("pages".to_owned(), stats.estimated_pages.max(1).to_string());
            args.insert("batches".to_owned(), total_batches.to_string());
            args.insert("interval".to_owned(), interval_min.to_string());
            args.insert("pages_per_batch".to_owned(), pages_per_batch.to_string());
            args.insert("eta".to_owned(), eta_text.clone());
            args.insert(
                "daily_rec".to_owned(),
                recommended_daily_min.to_string(),
            );

            let aggressive = interval_min <= 2 && pages_per_batch >= 8;
            fields.insert(
                "reconcile_interval_min".to_owned(),
                LiveFieldFeedback {
                    description_key: Some(if aggressive {
                        "validate.reconcile_eta_aggressive".to_owned()
                    } else {
                        "validate.reconcile_eta_known".to_owned()
                    }),
                    description_args: Some(args),
                    severity: Some(if aggressive {
                        "warning".to_owned()
                    } else {
                        "info".to_owned()
                    }),
                    badge: Some(format!("≈ {eta_text}")),
                    ..Default::default()
                },
            );
        } else {
            let mut args = BTreeMap::new();
            args.insert("interval".to_owned(), interval_min.to_string());
            args.insert("pages_per_batch".to_owned(), pages_per_batch.to_string());
            args.insert(
                "default_interval".to_owned(),
                DEFAULT_RECONCILE_INTERVAL_MIN.to_string(),
            );
            args.insert(
                "default_pages".to_owned(),
                DEFAULT_RECONCILE_PAGES_PER_BATCH.to_string(),
            );
            fields.insert(
                "reconcile_interval_min".to_owned(),
                LiveFieldFeedback {
                    description_key: Some("validate.reconcile_eta_pending".to_owned()),
                    description_args: Some(args),
                    severity: Some("info".to_owned()),
                    badge: Some(format!("{interval_min}m")),
                    ..Default::default()
                },
            );
        }
    }

    // 3. Warn if `poll_interval_sec` is very aggressive (< 30s).
    if watch_mode == WatchMode::Life && !auth_mode.is_open() && cfg.poll_interval_sec < 30 {
        fields.insert(
            "poll_interval_sec".to_owned(),
            LiveFieldFeedback {
                description_key: Some("validate.poll_too_fast".to_owned()),
                severity: Some("warning".to_owned()),
                ..Default::default()
            },
        );
    }

    LiveValidateResponse {
        status: "done".to_owned(),
        message: None,
        message_key: None,
        message_args: None,
        severity: None,
        fields,
    }
}

pub fn estimate_total_batches(stats: &InstanceProjectionStats, pages_per_batch: u64) -> u64 {
    let ppb = pages_per_batch.max(1);
    if !stats.partition_pages.is_empty() {
        stats
            .partition_pages
            .iter()
            .map(|&pages| pages.max(1).div_ceil(ppb))
            .sum::<u64>()
            .max(1)
    } else if stats.partition_count > 0 {
        let avg_pages = stats
            .estimated_pages
            .max(stats.partition_count)
            .div_ceil(stats.partition_count);
        stats
            .partition_count
            .saturating_mul(avg_pages.div_ceil(ppb))
            .max(1)
    } else if stats.estimated_pages > 0 {
        stats.estimated_pages.div_ceil(ppb).max(1)
    } else {
        1
    }
}

pub fn format_duration_minutes(minutes: u64) -> String {
    if minutes < 60 {
        format!("{minutes} min")
    } else if minutes < 24 * 60 {
        let hours = minutes as f64 / 60.0;
        format!("{hours:.1} h")
    } else {
        let days = minutes as f64 / 1440.0;
        format!("{days:.1} d")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_partition_batch_eta_accurately() {
        let stats = InstanceProjectionStats {
            projection_count: 1,
            total_files: 12_000,
            total_dirs: 900,
            partition_count: 12,
            // 10 small partitions (1 page each) + 2 big partitions (6 pages each)
            partition_pages: vec![1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 6, 6],
            estimated_pages: 22,
        };
        // 3 pages/batch -> 10 * 1 + 2 * 2 = 14 batches
        assert_eq!(estimate_total_batches(&stats, 3), 14);
        assert_eq!(format_duration_minutes(14 * 10), "2.3 h");
        assert_eq!(format_duration_minutes(14 * 120), "1.2 d");
        assert_eq!(format_duration_minutes(45), "45 min");
    }

    #[test]
    fn flags_invalid_manual_cookie_in_live_validation() {
        let cfg = Drive115Config {
            auth_mode: "manual_cookie".to_owned(),
            cookie: "UID=123; CID=456".to_owned(),
            ..Drive115Config::default()
        };
        let resp = evaluate_config(&cfg, &InstanceProjectionStats::default());
        let cookie_fb = resp.fields.get("cookie").expect("cookie feedback");
        assert_eq!(
            cookie_fb.error_key.as_deref(),
            Some("error.invalid_cookie")
        );
    }
}

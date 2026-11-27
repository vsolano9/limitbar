//! Antigravity (Google's `agy` CLI, Google AI Pro/Ultra sign-in): weekly and
//! 5-hour pools for Gemini (`weekly`, `gemini`) and partner models
//! (`partner_weekly`, `partner`: Claude, GPT-OSS).
//!
//! Credentials: read-only from the freshest non-expired sign-in among:
//! - Windows Credential Manager `gemini:antigravity` (standalone `agy`),
//! - `<dir>\antigravity-cli\antigravity-oauth-token` (file-storage `agy`), and
//! - `<T3CODE_HOME|~/.t3>\userdata\providers\antigravity\*\antigravity-acp\antigravity-oauth-token`
//!   (T3 Code ACP profiles, which refresh file storage rather than Credential Manager).
//!
//! Each uses the same JSON (`token.access_token`, `token.expiry`, `id_token_email`).
//! The project comes from `<profile>\cache\default_project_id.txt` or
//! `<dir>\antigravity-cli\cache\default_project_id.txt` when present.
//! Endpoints, both read on every check: `GET aicode.googleapis.com/v1alpha:fetchQuotaStatus`
//! (group weekly + 5-hour summary buckets and per-model 5-hour reset times) and
//! `POST daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels`
//! (live 5-hour pools; the summary can report an untouched 0% 5-hour window
//! while these count real usage). Weekly windows come from the summary, each
//! 5-hour pool from whichever reports more usage, and either one alone when the
//! other fails. A group's summary weekly is left out while its summary 5-hour
//! window clearly under-counts the live pool (see `merge_quota`).
//! Plan from `v1internal:loadCodeAssist` (`paidTier.name`).
//! Undocumented: every field is optional.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::values::credential;
use super::{Outcome, Profile, expired, json_body, now};
use crate::net::Http;
use crate::time::parse_iso8601;
use crate::usage::{AG_GEMINI, AG_PARTNER, AG_PARTNER_WEEKLY, Label, Reading, WEEKLY, Window};

pub const CREDENTIAL: &str = "gemini:antigravity";
const TOKEN_FILE: &str = "antigravity-oauth-token";
const AICODE_HOST: &str = "aicode.googleapis.com";
const QUOTA_STATUS_PATH: &str = "/v1alpha:fetchQuotaStatus";
const HOST: &str = "daily-cloudcode-pa.googleapis.com";
/// The endpoints serve only clients that name Antigravity in the user agent
/// (cloudcode-pa returns HTTP 403 otherwise), so Limitbar names itself and the
/// client whose quota it reads.
const USER_AGENT: &str = concat!("Limitbar/", env!("CARGO_PKG_VERSION"), " antigravity");
const IDLE: &str = "Sign-in token expired or revoked. Showing the last values; run agy to refresh it.";

fn t3_token_paths() -> Vec<PathBuf> {
    let t3_home =
        std::env::var_os("T3CODE_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| crate::config::home().join(".t3"));
    let root = t3_home.join("userdata").join("providers").join("antigravity");
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> =
        entries.flatten().map(|e| e.path().join("antigravity-acp").join(TOKEN_FILE)).filter(|p| p.is_file()).collect();
    out.sort();
    out
}

fn read_project_id(primary_dir: &Path, fallback_dir: &Path) -> Option<String> {
    for base in [primary_dir, fallback_dir] {
        if let Ok(s) = std::fs::read_to_string(base.join("cache").join("default_project_id.txt")) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

struct Candidate {
    token: String,
    email: Option<String>,
    expiry: Option<i64>,
    project_dir: PathBuf,
}

fn collect_candidates(dir: &Path) -> (Vec<Candidate>, bool, bool) {
    let cli_dir = dir.join("antigravity-cli");
    let mut raw_sources: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(raw) = credential(CREDENTIAL) {
        raw_sources.push((raw, cli_dir.clone()));
    }
    let standalone = cli_dir.join(TOKEN_FILE);
    if let Ok(raw) = std::fs::read_to_string(&standalone) {
        raw_sources.push((raw, cli_dir.clone()));
    }
    for path in t3_token_paths() {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            let pdir = path.parent().map_or_else(|| cli_dir.clone(), Path::to_path_buf);
            raw_sources.push((raw, pdir));
        }
    }
    let mut fresh = Vec::new();
    let mut saw_expired = false;
    let mut saw_bad_json = false;
    for (raw, project_dir) in raw_sources {
        let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let Ok(auth) = serde_json::from_str::<Value>(text) else {
            saw_bad_json = true;
            continue;
        };
        let Some(token) = auth["token"]["access_token"].as_str().filter(|t| !t.is_empty()) else {
            continue;
        };
        let expiry = auth["token"]["expiry"].as_str().and_then(parse_iso8601);
        if expired(expiry) {
            saw_expired = true;
            continue;
        }
        fresh.push(Candidate { token: token.to_owned(), email: auth["id_token_email"].as_str().map(str::to_owned), expiry, project_dir });
    }
    // Prefer the token with the latest known expiry so a live T3 or CLI sign-in
    // wins over a stale one.
    fresh.sort_by(|a, b| b.expiry.unwrap_or(i64::MIN).cmp(&a.expiry.unwrap_or(i64::MIN)));
    (fresh, saw_expired, saw_bad_json)
}

/// Whether `agy` (standalone or in a T3 profile) has stored a sign-in on this PC.
pub fn signed_in() -> bool {
    credential(CREDENTIAL).is_ok()
        || crate::config::home().join(".gemini").join("antigravity-cli").join(TOKEN_FILE).is_file()
        || !t3_token_paths().is_empty()
}

pub fn fetch(http: &Http, dir: &Path, profile: &mut Profile) -> Result<Reading, Outcome> {
    let (candidates, saw_expired, saw_bad_json) = collect_candidates(dir);
    if candidates.is_empty() {
        if saw_expired {
            return Err(Outcome::Idle(IDLE.into()));
        }
        if saw_bad_json {
            return Err(Outcome::Failed("Antigravity sign-in is not JSON".into()));
        }
        return Err(Outcome::Failed("Antigravity is not signed in (run agy)".into()));
    }
    let fallback_dir = dir.join("antigravity-cli");
    let mut last_idle: Option<Outcome> = None;
    for cand in candidates {
        let bearer = format!("Bearer {}", cand.token);
        let get_headers = [("Authorization", bearer.as_str()), ("Accept", "application/json"), ("User-Agent", USER_AGENT)];
        let post_headers = [
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
            ("User-Agent", USER_AGENT),
        ];
        let call =
            |method: &str, body: &Value| http.post(HOST, &format!("/v1internal:{method}"), &post_headers, body.to_string().as_bytes());

        let at = now();
        // A transport error or unexpected status leaves only the per-model pools below.
        let quota = match http.get(AICODE_HOST, QUOTA_STATUS_PATH, &get_headers) {
            Ok(resp) if resp.status == 401 => {
                last_idle = Some(Outcome::Idle(IDLE.into()));
                continue;
            }
            Ok(resp) if resp.status == 429 => return Err(super::limited(resp.retry_after)),
            Ok(resp) if resp.status == 200 => serde_json::from_slice::<Value>(&resp.body).ok().and_then(|v| parse_quota_status(&v, at)),
            _ => None,
        };

        // Always read the per-model pools too: the summary can report an
        // untouched 5-hour window (0% with a sliding reset) while these count
        // the live usage with its real reset.
        let project = read_project_id(&cand.project_dir, &fallback_dir);
        let body = project.map_or_else(|| serde_json::json!({}), |p| serde_json::json!({ "project": p }));
        let models = json_body(call("fetchAvailableModels", &body), IDLE);
        // A 429 here backs off the whole source, as on the summary GET: the
        // summary alone may be the suspect untouched 0% this read exists to correct.
        if let Err(Outcome::Limited(until)) = models {
            return Err(Outcome::Limited(until));
        }
        let pools = models.as_ref().ok().and_then(|v| parse_models(v, at));

        let mut r = match merge_quota(quota, pools, at) {
            Some(r) => r,
            None => match models {
                Err(Outcome::Idle(msg)) => {
                    last_idle = Some(Outcome::Idle(msg));
                    continue;
                }
                Err(other) => return Err(other),
                Ok(_) => return Err(Outcome::Failed("unexpected quota response from Antigravity".into())),
            },
        };

        if !profile.plan_checked
            && let Ok(v) = json_body(call("loadCodeAssist", &serde_json::json!({ "metadata": { "ideType": "ANTIGRAVITY" } })), IDLE)
        {
            profile.plan = plan(&v).or(profile.plan.take());
            profile.plan_checked = true;
        }
        r.email = cand.email.or_else(|| profile.email.clone());
        r.plan = profile.plan.clone();
        return Ok(r);
    }
    Err(last_idle.unwrap_or_else(|| Outcome::Idle(IDLE.into())))
}

/// Maps a `quotaSummary` bucket to `(window_key, optional 5-hour pool index for fallback resetTime)`.
fn quota_bucket_key(bucket_id: &str, group_name: &str, window_label: &str) -> Option<(&'static str, Option<usize>)> {
    match bucket_id {
        "gemini-weekly" => Some((WEEKLY, None)),
        "gemini-5h" => Some((AG_GEMINI, Some(0))),
        "3p-weekly" => Some((AG_PARTNER_WEEKLY, None)),
        "3p-5h" => Some((AG_PARTNER, Some(1))),
        _ => {
            let is_gemini = bucket_id.starts_with("gemini") || group_name.starts_with("gemini");
            let is_partner = bucket_id.starts_with("3p") || group_name.contains("claude") || group_name.contains("gpt");
            match (is_gemini, is_partner, window_label) {
                (true, _, "weekly") => Some((WEEKLY, None)),
                (true, _, "5h") => Some((AG_GEMINI, Some(0))),
                (_, true, "weekly") => Some((AG_PARTNER_WEEKLY, None)),
                (_, true, "5h") => Some((AG_PARTNER, Some(1))),
                _ => None,
            }
        }
    }
}

/// Parses `v1alpha:fetchQuotaStatus`: reads `quotaSummary.groups` for weekly
/// and 5-hour Gemini and partner pools, using top-level 5-hour `buckets` when
/// an untouched summary bucket omits `resetTime` (or when `quotaSummary` is absent).
fn parse_quota_status(v: &Value, now: i64) -> Option<Reading> {
    let mut fallback_5h_reset: [Option<i64>; 2] = [None, None];
    let mut fallback_5h_pool: [Option<(f64, i64)>; 2] = [None, None];
    if let Some(buckets) = v.get("buckets").and_then(Value::as_array) {
        for b in buckets {
            let Some(id) = b["model"]["modelId"].as_str() else { continue };
            let Some(reset) = b["resetTime"].as_str().and_then(parse_iso8601) else { continue };
            let idx = usize::from(!id.starts_with("gemini"));
            fallback_5h_reset[idx] = Some(fallback_5h_reset[idx].map_or(reset, |r| r.min(reset)));
            // `remainingFraction` is a non-optional proto3 float, so 0.0 is omitted in JSON.
            let left = b["remainingFraction"].as_f64().unwrap_or(0.0);
            fallback_5h_pool[idx] = Some(match fallback_5h_pool[idx] {
                Some((l, r)) => (l.min(left), r.min(reset)),
                None => (left, reset),
            });
        }
    }

    let mut r = Reading::new(now);
    if let Some(groups) = v.pointer("/quotaSummary/groups").and_then(Value::as_array) {
        for group in groups {
            let gname = group["displayName"].as_str().unwrap_or("").to_ascii_lowercase();
            for b in group.get("buckets").and_then(Value::as_array).into_iter().flatten() {
                if b["disabled"].as_bool() == Some(true) {
                    continue;
                }
                let bid = b["bucketId"].as_str().unwrap_or("");
                let win_label = b["refreshWindowLabel"].as_str().or_else(|| b["window"].as_str()).unwrap_or("");
                let Some((key, is_5h_idx)) = quota_bucket_key(bid, &gname, win_label) else { continue };
                // Proto3 omits `remainingFraction` when 0.0 (100% exhausted).
                let left = if let Some(f) = b["remainingFraction"].as_f64() {
                    f
                } else if b["resetTime"].is_string() || !win_label.is_empty() || b["displayName"].is_string() {
                    0.0
                } else {
                    continue;
                };
                let used = ((1.0 - left) * 100.0).clamp(0.0, 100.0);
                let resets_at =
                    b["resetTime"].as_str().and_then(parse_iso8601).or_else(|| is_5h_idx.and_then(|i| fallback_5h_reset[i])).unwrap_or(0);
                r.add(key, Window::pct(used, resets_at));
                if key == WEEKLY && r.label(WEEKLY).is_none() {
                    r.labels.push(Label { key: WEEKLY.to_owned(), name: Some("Gemini models (weekly)".into()), ..Default::default() });
                }
            }
        }
    }

    if r.windows.is_empty() {
        for (key, pool) in [AG_GEMINI, AG_PARTNER].into_iter().zip(fallback_5h_pool) {
            if let Some((left, reset)) = pool {
                r.add(key, Window::pct(((1.0 - left) * 100.0).clamp(0.0, 100.0), reset));
            }
        }
    }

    r.sort_known();
    (!r.windows.is_empty()).then_some(r)
}

/// Fallback parser for `v1internal:fetchAvailableModels`: models in one pool
/// share a 5-hour quota, so each pool shows its least remaining fraction and the
/// earliest reset among its models. Models without a reset time have no limit.
fn parse_models(v: &Value, now: i64) -> Option<Reading> {
    let models = v.get("models")?.as_object()?;
    let mut pools: [Option<(f64, i64)>; 2] = [None, None];
    for (id, m) in models {
        let q = &m["quotaInfo"];
        let (Some(left), Some(reset)) = (q["remainingFraction"].as_f64(), q["resetTime"].as_str().and_then(parse_iso8601)) else {
            continue;
        };
        let pool = &mut pools[usize::from(!id.starts_with("gemini"))];
        *pool = Some(match *pool {
            Some((l, r)) => (l.min(left), r.min(reset)),
            None => (left, reset),
        });
    }
    let mut r = Reading::new(now);
    for (key, pool) in [AG_GEMINI, AG_PARTNER].into_iter().zip(pools) {
        if let Some((left, reset)) = pool {
            r.add(key, Window::pct(((1.0 - left) * 100.0).clamp(0.0, 100.0), reset));
        }
    }
    r.sort_known();
    (!r.windows.is_empty()).then_some(r)
}

/// Percentage points a live pool may lead the summary's own 5-hour window
/// (usage landing between the two reads) before the summary counts as stale.
const STALE_SUMMARY_MARGIN: f64 = 1.0;

/// Combines the `fetchQuotaStatus` summary with the `fetchAvailableModels`
/// pools. Weekly windows come only from the summary. For each 5-hour pool the
/// reading with more usage wins, with its own reset, as long as that reset is
/// still ahead; either reading alone is used when the other failed.
///
/// When a live pool counts clearly more than the summary's 5-hour window for
/// the same models, the summary is not counting this account's usage (agy reads
/// it in shadow mode), so that group's weekly window is only a placeholder
/// (0% with a reset sliding to now + 7 days) and is left out rather than shown
/// as a reading.
fn merge_quota(quota: Option<Reading>, pools: Option<Reading>, now: i64) -> Option<Reading> {
    let (mut r, pools) = match (quota, pools) {
        (Some(q), Some(p)) => (q, p),
        (q, p) => return q.or(p),
    };
    let mut stale: Vec<&str> = Vec::new();
    for (key, weekly) in [(AG_GEMINI, WEEKLY), (AG_PARTNER, AG_PARTNER_WEEKLY)] {
        let Some(live) = pools.get(key).filter(|w| w.resets_at > now) else { continue };
        match r.windows.iter_mut().find(|(k, _)| k == key) {
            Some((_, w)) => {
                let summary = w.effective(now);
                if live.used > summary + STALE_SUMMARY_MARGIN {
                    stale.push(weekly);
                }
                if live.used > summary {
                    *w = live;
                }
            }
            None => r.windows.push((key.to_owned(), live)),
        }
    }
    r.windows.retain(|(k, _)| !stale.contains(&k.as_str()));
    r.labels.retain(|l| !stale.contains(&l.key.as_str()));
    r.sort_known();
    Some(r)
}

/// `paidTier.name` ("Google AI Pro", "Google AI Ultra"), else `currentTier.name`.
fn plan(v: &Value) -> Option<String> {
    ["paidTier", "currentTier"].into_iter().find_map(|k| v[k]["name"].as_str().filter(|s| !s.is_empty()).map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_status_weekly_and_5h() {
        let v: Value = serde_json::from_str(
            r#"{
                "buckets": [
                    {"remainingFraction": 1, "resetTime": "1970-01-01T05:00:00Z", "model": {"modelId": "claude-opus-5-5"}},
                    {"remainingFraction": 0.77, "resetTime": "1970-01-01T04:00:00Z", "model": {"modelId": "gemini-3.8-flash"}}
                ],
                "quotaSummary": {
                    "groups": [
                        {
                            "displayName": "Gemini Models",
                            "buckets": [
                                {"bucketId": "gemini-weekly", "displayName": "Weekly Limit Remaining", "refreshWindowLabel": "weekly", "remainingFraction": 0.94, "resetTime": "1970-01-08T00:00:00Z"},
                                {"bucketId": "gemini-5h", "displayName": "Five Hour Limit Remaining", "refreshWindowLabel": "5h", "remainingFraction": 0.75}
                            ]
                        },
                        {
                            "displayName": "Claude and GPT models",
                            "buckets": [
                                {"bucketId": "3p-weekly", "displayName": "Weekly Limit Remaining", "refreshWindowLabel": "weekly", "remainingFraction": 1},
                                {"bucketId": "3p-5h", "displayName": "Five Hour Limit Remaining", "refreshWindowLabel": "5h", "remainingFraction": 1},
                                {"bucketId": "3p-extra", "displayName": "Disabled", "disabled": true, "refreshWindowLabel": "weekly", "remainingFraction": 0.5}
                            ]
                        }
                    ]
                }
            }"#,
        )
        .unwrap();
        let r = parse_quota_status(&v, 0).unwrap();
        assert_eq!(r.windows.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), [WEEKLY, AG_GEMINI, AG_PARTNER, AG_PARTNER_WEEKLY]);
        let wk = r.get(WEEKLY).unwrap();
        assert!((wk.used - 6.0).abs() < 1e-6);
        assert_eq!(wk.resets_at, 604_800);
        assert_eq!(r.label(WEEKLY).and_then(|l| l.name.as_deref()), Some("Gemini models (weekly)"));
        assert_eq!(r.get(AG_GEMINI), Some(Window::pct(25.0, 14_400)));
        assert_eq!(r.get(AG_PARTNER), Some(Window::pct(0.0, 18_000)));
        assert_eq!(r.get(AG_PARTNER_WEEKLY), Some(Window::pct(0.0, 0)));

        // Proto3 omits remainingFraction when 0.0 (100% exhausted).
        let exhausted: Value = serde_json::from_str(
            r#"{"quotaSummary":{"groups":[{"displayName":"Gemini Models","buckets":[
                {"bucketId":"gemini-5h","displayName":"Five Hour Limit Remaining","refreshWindowLabel":"5h","resetTime":"1970-01-01T05:00:00Z"}
            ]}]}}"#,
        )
        .unwrap();
        let r_ex = parse_quota_status(&exhausted, 0).unwrap();
        assert_eq!(r_ex.get(AG_GEMINI), Some(Window::pct(100.0, 18_000)));
    }

    fn reading(windows: &[(&str, f64, i64)]) -> Reading {
        let mut r = Reading::new(0);
        for &(k, used, reset) in windows {
            r.add(k, Window::pct(used, reset));
        }
        r.sort_known();
        r
    }

    #[test]
    fn merge_prefers_live_5h_usage() {
        let now = 1_000;
        // Summary says 0% with a sliding reset; the pools count 34% with the real reset.
        // The summary is not counting Gemini usage, so its Gemini weekly placeholder goes;
        // the partner group agrees (0% both), so its weekly stays.
        let mut quota =
            reading(&[(WEEKLY, 0.0, 605_800), (AG_GEMINI, 0.0, 19_000), (AG_PARTNER, 0.0, 19_000), (AG_PARTNER_WEEKLY, 0.0, 0)]);
        quota.labels.push(Label { key: WEEKLY.to_owned(), name: Some("Gemini models (weekly)".into()), ..Default::default() });
        let pools = reading(&[(AG_GEMINI, 34.3, 4_300), (AG_PARTNER, 0.0, 19_000)]);
        let r = merge_quota(Some(quota), Some(pools), now).unwrap();
        assert_eq!(r.windows.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), [AG_GEMINI, AG_PARTNER, AG_PARTNER_WEEKLY]);
        assert_eq!(r.get(AG_GEMINI), Some(Window::pct(34.3, 4_300)));
        assert_eq!(r.get(AG_PARTNER), Some(Window::pct(0.0, 19_000)));
        assert_eq!(r.get(WEEKLY), None);
        assert!(r.label(WEEKLY).is_none());
        assert_eq!(r.get(AG_PARTNER_WEEKLY), Some(Window::pct(0.0, 0)));

        // A stale partner summary drops only the partner weekly.
        let quota =
            reading(&[(WEEKLY, 6.0, 605_800), (AG_GEMINI, 23.0, 9_000), (AG_PARTNER, 0.0, 19_000), (AG_PARTNER_WEEKLY, 0.0, 605_800)]);
        let pools = reading(&[(AG_GEMINI, 23.0, 9_000), (AG_PARTNER, 12.0, 8_000)]);
        let r = merge_quota(Some(quota), Some(pools), now).unwrap();
        assert_eq!(r.get(WEEKLY), Some(Window::pct(6.0, 605_800)));
        assert_eq!(r.get(AG_PARTNER), Some(Window::pct(12.0, 8_000)));
        assert_eq!(r.get(AG_PARTNER_WEEKLY), None);

        // Within the margin (usage landing between the two reads): the summary is live.
        let quota = reading(&[(WEEKLY, 6.0, 605_800), (AG_GEMINI, 23.0, 9_000)]);
        let pools = reading(&[(AG_GEMINI, 23.4, 9_000)]);
        let r = merge_quota(Some(quota), Some(pools), now).unwrap();
        assert_eq!(r.get(WEEKLY), Some(Window::pct(6.0, 605_800)));
        assert_eq!(r.get(AG_GEMINI), Some(Window::pct(23.4, 9_000)));

        // No usage anywhere: the untouched weekly is a true 0%.
        let quota = reading(&[(WEEKLY, 0.0, 605_800), (AG_GEMINI, 0.0, 19_000)]);
        let pools = reading(&[(AG_GEMINI, 0.0, 19_000)]);
        assert_eq!(merge_quota(Some(quota), Some(pools), now).unwrap().get(WEEKLY), Some(Window::pct(0.0, 605_800)));

        // The summary counts more: keep it and its reset.
        let quota = reading(&[(WEEKLY, 12.0, 605_800), (AG_GEMINI, 40.0, 9_000)]);
        let pools = reading(&[(AG_GEMINI, 10.0, 4_300), (AG_PARTNER, 5.0, 8_000)]);
        let r = merge_quota(Some(quota), Some(pools), now).unwrap();
        assert_eq!(r.get(AG_GEMINI), Some(Window::pct(40.0, 9_000)));
        assert_eq!(r.get(WEEKLY), Some(Window::pct(12.0, 605_800)));
        // A pool the summary lacks is added.
        assert_eq!(r.get(AG_PARTNER), Some(Window::pct(5.0, 8_000)));

        // A pool whose reset has passed is stale and ignored.
        let quota = reading(&[(AG_GEMINI, 0.0, 19_000)]);
        let pools = reading(&[(AG_GEMINI, 34.3, 900)]);
        assert_eq!(merge_quota(Some(quota), Some(pools), now).unwrap().get(AG_GEMINI), Some(Window::pct(0.0, 19_000)));

        // Either endpoint alone.
        let quota = reading(&[(WEEKLY, 7.0, 605_800), (AG_GEMINI, 5.0, 19_000)]);
        assert_eq!(merge_quota(Some(quota.clone()), None, now).unwrap().windows, quota.windows);
        let pools = reading(&[(AG_GEMINI, 34.3, 4_300), (AG_PARTNER, 0.0, 19_000)]);
        assert_eq!(merge_quota(None, Some(pools.clone()), now).unwrap().windows, pools.windows);
        assert!(merge_quota(None, None, now).is_none());
    }

    #[test]
    fn pools_and_plan() {
        let v: Value = serde_json::from_str(
            r#"{"models":{
                "gemini-3-flash":{"quotaInfo":{"remainingFraction":0.75,"resetTime":"1970-01-01T05:00:00Z"}},
                "gemini-2.5-pro":{"quotaInfo":{"remainingFraction":0.5,"resetTime":"1970-01-01T05:00:00Z"}},
                "claude-opus-5-5-high":{"quotaInfo":{"remainingFraction":1,"resetTime":"1970-01-01T05:01:00Z"}},
                "tab_flash_lite_preview":{"quotaInfo":{"remainingFraction":1}}}}"#,
        )
        .unwrap();
        let r = parse_models(&v, 0).unwrap();
        assert_eq!(r.get(AG_GEMINI), Some(Window::pct(50.0, 18_000)));
        assert_eq!(r.get(AG_PARTNER), Some(Window::pct(0.0, 18_060)));
        assert!(parse_models(&serde_json::json!({"models":{}}), 0).is_none());
        let p: Value = serde_json::from_str(r#"{"currentTier":{"name":"Antigravity"},"paidTier":{"name":"Google AI Pro"}}"#).unwrap();
        assert_eq!(plan(&p).as_deref(), Some("Google AI Pro"));
    }
}

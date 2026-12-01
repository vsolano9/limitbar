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
//! Endpoint: `POST daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary`
//! (the same authoritative summary `agy /usage` reads: Gemini weekly + 5-hour
//! and partner weekly + 5-hour). Falls back to (or fills an omitted 5-hour
//! `resetTime` from) `POST daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels`
//! when the summary fails, omits `gemini`, or leaves an untouched 5-hour reset
//! blank. Plan from `v1internal:loadCodeAssist` (`paidTier.name`).
//! Undocumented: every field is optional.

use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::values::credential;
use super::{Outcome, Profile, expired, json_body, non_empty, now};
use crate::net::Http;
use crate::time::parse_iso8601;
use crate::usage::{AG_GEMINI, AG_PARTNER, AG_PARTNER_WEEKLY, Label, Reading, WEEKLY, Window};

pub const CREDENTIAL: &str = "gemini:antigravity";
const TOKEN_FILE: &str = "antigravity-oauth-token";
const HOST: &str = "daily-cloudcode-pa.googleapis.com";
/// The endpoints require `antigravity` in the user agent (HTTP 403 otherwise),
/// and `v1internal:retrieveUserQuotaSummary` omits the `Gemini Models` group
/// (weekly + 5-hour) unless the user agent carries the CLI's own
/// `antigravity/cli/<version>` token at or above the server's floor (between
/// `1.2.0` and `1.5.0` on 2026-12-01; `agy` 1.5.20 sends `antigravity/cli/1.5.20`).
/// The former `antigravity/<version>` form no longer qualifies. Limitbar names
/// itself and the client whose quota it reads.
const USER_AGENT: &str = concat!("Limitbar/", env!("CARGO_PKG_VERSION"), " antigravity/cli/3.0.0");
/// Requests one check may send, across every sign-in it tries.
const REQUESTS_PER_CHECK: u8 = 2;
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
        if let Ok(s) = std::fs::read_to_string(base.join("cache").join("default_project_id.txt"))
            && let Some(id) = non_empty(s.strip_prefix('\u{feff}').unwrap_or(&s))
        {
            return Some(id.to_owned());
        }
    }
    None
}

struct Candidate {
    token: String,
    email: Option<String>,
    expiry: Option<i64>,
    /// The project the quota requests name, resolved once per check.
    project: Option<String>,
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
        fresh.push(Candidate {
            token: token.to_owned(),
            email: auth["id_token_email"].as_str().and_then(non_empty).map(str::to_owned),
            expiry,
            project: read_project_id(&project_dir, &cli_dir),
        });
    }
    // Prefer the token with the latest known expiry so a live T3 or CLI sign-in
    // wins over a stale one.
    fresh.sort_by(|a, b| b.expiry.unwrap_or(i64::MIN).cmp(&a.expiry.unwrap_or(i64::MIN)));
    (dedup_requests(fresh), saw_expired, saw_bad_json)
}

/// Drops repeats of the same request (token and project), keeping the first
/// and any account name a repeat carries. The same token with another project
/// stays a separate candidate (the project decides which quota answers) but
/// shares the account name: one token is one account.
fn dedup_requests(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::with_capacity(candidates.len());
    for c in candidates {
        match out.iter_mut().find(|o| o.token == c.token && o.project == c.project) {
            Some(first) => {
                if first.email.is_none() {
                    first.email = c.email;
                }
            }
            None => out.push(c),
        }
    }
    for i in 0..out.len() {
        if out[i].email.is_none() {
            out[i].email = out.iter().find(|o| o.token == out[i].token && o.email.is_some()).and_then(|o| o.email.clone());
        }
    }
    out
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
    let candidates = rotate_rejected(candidates, &mut profile.rejected);
    let mut last_idle: Option<Outcome> = None;
    // At most two requests per check, across every sign-in tried. Sign-ins the
    // provider rejected go last, so a later check reaches the next one.
    let budget = Cell::new(REQUESTS_PER_CHECK);
    for (cand, print) in candidates {
        if budget.get() == 0 {
            break;
        }
        let bearer = format!("Bearer {}", cand.token);
        let headers = [
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
            ("User-Agent", USER_AGENT),
        ];
        let call = |method: &str, body: &Value| {
            budget.set(budget.get() - 1);
            http.post(HOST, &format!("/v1internal:{method}"), &headers, body.to_string().as_bytes())
        };

        let at = now();
        let body = cand.project.as_deref().map_or_else(|| serde_json::json!({}), |p| serde_json::json!({ "project": p }));

        // 401 means this sign-in is rejected: try the next one. A 403 can be
        // specific to the summary endpoint, so `fetchAvailableModels` still gets
        // a chance with the same sign-in before moving on.
        let summary_raw = call("retrieveUserQuotaSummary", &body);
        let summary_forbidden = matches!(&summary_raw, Ok(resp) if resp.status == 403);
        let summary_resp = json_body(summary_raw, IDLE);
        let summary = match &summary_resp {
            Err(Outcome::Idle(msg)) if !summary_forbidden => {
                last_idle = Some(Outcome::Idle(msg.clone()));
                reject(&mut profile.rejected, print);
                continue;
            }
            Err(Outcome::Limited(until)) => return Err(Outcome::Limited(*until)),
            Ok(v) => parse_quota_summary(v, at),
            Err(Outcome::Idle(_) | Outcome::Failed(_) | Outcome::Fresh(_)) => None,
        };

        // Call `fetchAvailableModels` only when the summary failed, omitted the
        // Gemini 5-hour pool (e.g. if a future server gate drops `Gemini Models`),
        // or omitted its 5-hour `resetTime` because the window is untouched
        // (downstream consumers expect a future reset timestamp on `gemini`).
        let need_pools = summary.as_ref().and_then(|r| r.get(AG_GEMINI)).is_none_or(|w| w.resets_at <= at);
        let pools_tried = need_pools && budget.get() > 0;
        let pools = if pools_tried {
            let models = json_body(call("fetchAvailableModels", &body), IDLE);
            if let Err(Outcome::Limited(until)) = models {
                return Err(Outcome::Limited(until));
            }
            match models {
                Ok(ref v) => parse_models(v, at),
                Err(Outcome::Idle(msg)) if summary.is_none() => {
                    last_idle = Some(Outcome::Idle(msg));
                    reject(&mut profile.rejected, print);
                    continue;
                }
                Err(other) if summary.is_none() => {
                    reject(&mut profile.rejected, print);
                    return Err(other);
                }
                Err(_) => None,
            }
        } else {
            None
        };

        let mut r = match merge_quota(summary, pools, at) {
            Some(r) => r,
            None => {
                // Nothing usable from this sign-in. When its fallback was asked
                // too, the next check tries the other sign-ins first; one whose
                // fallback had no request left stays first for it.
                if pools_tried {
                    reject(&mut profile.rejected, print);
                }
                match summary_resp {
                    Err(Outcome::Idle(msg)) => {
                        last_idle = Some(Outcome::Idle(msg));
                        continue;
                    }
                    Err(other) => return Err(other),
                    Ok(_) => return Err(Outcome::Failed("unexpected quota response from Antigravity".into())),
                }
            }
        };

        adopt_account(profile, cand.email.as_deref(), fingerprint(&cand.token));

        // The plan waits for a check with a request to spare (one that did not
        // need the fallback). Its 429 backs off the source like the others.
        if !profile.plan_checked && budget.get() > 0 {
            match json_body(call("loadCodeAssist", &serde_json::json!({ "metadata": { "ideType": "ANTIGRAVITY" } })), IDLE) {
                Ok(v) => {
                    profile.plan = plan(&v).or(profile.plan.take());
                    profile.plan_checked = true;
                }
                Err(Outcome::Limited(until)) => return Err(Outcome::Limited(until)),
                Err(_) => {}
            }
        }
        r.email = profile.email.clone();
        r.plan = profile.plan.clone();
        // A reading without a current Gemini 5-hour window after the fallback
        // was asked is still shown, but the next check tries the other sign-ins
        // first: one of them may report the full quota.
        if pools_tried && !r.get(AG_GEMINI).is_some_and(|w| w.resets_at > at) {
            reject(&mut profile.rejected, print);
        } else {
            profile.rejected.retain(|p| *p != print);
        }
        return Ok(r);
    }
    Err(last_idle.unwrap_or_else(|| Outcome::Idle(IDLE.into())))
}

/// Non-reversible fingerprint of a sign-in, kept only in memory.
fn fingerprint(token: &str) -> u64 {
    let mut h = DefaultHasher::new();
    token.hash(&mut h);
    h.finish()
}

/// Fingerprint of one quota request (sign-in and project), kept only in memory.
fn request_fingerprint(token: &str, project: Option<&str>) -> u64 {
    let mut h = DefaultHasher::new();
    token.hash(&mut h);
    project.hash(&mut h);
    h.finish()
}

/// Keeps the plan (and the account name) with the account that supplied it.
/// The account is the sign-in's email when it has one (so a refreshed token of
/// the same account keeps its plan), else the sign-in itself; the same token
/// under another project, named or not, is the same account. Values seeded
/// from the cache belong to the cached email. On a change of account the old
/// plan is dropped until this account's own plan request answers.
/// Blank account names count as none.
fn adopt_account(profile: &mut Profile, email: Option<&str>, token_print: u64) {
    let email = email.and_then(non_empty);
    let email_owner = email.map(|e| fingerprint(&e.to_lowercase()));
    let cached = profile.email.as_deref().and_then(non_empty);
    let same_token = profile.plan_token == Some(token_print);
    let same = match email {
        Some(e) => {
            profile.plan_owner == email_owner
                || (profile.plan_owner.is_none() && cached.is_some_and(|c| c.eq_ignore_ascii_case(e)))
                || (same_token && cached.is_none() && profile.plan_owner == Some(token_print))
        }
        None => same_token || profile.plan_owner == Some(token_print),
    };
    if !same {
        profile.plan = None;
        profile.plan_checked = false;
        profile.email = None;
        profile.plan_owner = email_owner.or(Some(token_print));
    }
    if let Some(e) = email {
        profile.email = Some(e.to_owned());
        profile.plan_owner = email_owner;
    }
    profile.plan_token = Some(token_print);
}

fn reject(rejected: &mut Vec<u64>, print: u64) {
    if !rejected.contains(&print) {
        rejected.push(print);
    }
}

/// Puts requests (sign-in and project) rejected in earlier checks after the
/// others (keeping the expiry order within each group) and forgets
/// fingerprints that no longer match a request. Once every request has been
/// rejected they all get a fresh try, so a temporary refusal recovers.
fn rotate_rejected(candidates: Vec<Candidate>, rejected: &mut Vec<u64>) -> Vec<(Candidate, u64)> {
    let printed: Vec<(Candidate, u64)> = candidates
        .into_iter()
        .map(|c| {
            let p = request_fingerprint(&c.token, c.project.as_deref());
            (c, p)
        })
        .collect();
    rejected.retain(|r| printed.iter().any(|(_, p)| p == r));
    if printed.iter().all(|(_, p)| rejected.contains(p)) {
        rejected.clear();
    }
    let (mut order, last): (Vec<_>, Vec<_>) = printed.into_iter().partition(|(_, p)| !rejected.contains(p));
    order.extend(last);
    order
}

/// Maps a quota summary bucket to a Limitbar window key.
fn quota_bucket_key(bucket_id: &str, group_name: &str, window_label: &str) -> Option<&'static str> {
    match bucket_id {
        "gemini-weekly" => Some(WEEKLY),
        "gemini-5h" => Some(AG_GEMINI),
        "3p-weekly" => Some(AG_PARTNER_WEEKLY),
        "3p-5h" => Some(AG_PARTNER),
        _ => {
            let is_gemini = bucket_id.starts_with("gemini") || group_name.starts_with("gemini");
            let is_partner = bucket_id.starts_with("3p") || group_name.contains("claude") || group_name.contains("gpt");
            match (is_gemini, is_partner, window_label) {
                (true, _, "weekly") => Some(WEEKLY),
                (true, _, "5h") => Some(AG_GEMINI),
                (_, true, "weekly") => Some(AG_PARTNER_WEEKLY),
                (_, true, "5h") => Some(AG_PARTNER),
                _ => None,
            }
        }
    }
}

fn add_summary_bucket(r: &mut Reading, b: &Value, group_name: &str) {
    if b["disabled"].as_bool() == Some(true) {
        return;
    }
    let bid = b["bucketId"].as_str().unwrap_or("");
    let win_label = b["window"].as_str().or_else(|| b["refreshWindowLabel"].as_str()).unwrap_or("");
    let Some(key) = quota_bucket_key(bid, group_name, win_label) else { return };
    // `remaining` is a proto3 `oneof { remainingFraction, remainingAmount }`;
    // skip amount-only buckets, and treat an omitted fraction on a populated
    // bucket as 0.0 (100% exhausted).
    let left = if let Some(f) = b["remainingFraction"].as_f64() {
        f
    } else if b["remainingAmount"].is_number() || b["remainingAmount"].is_string() {
        return;
    } else if b["resetTime"].is_string() || !win_label.is_empty() || b["displayName"].is_string() {
        0.0
    } else {
        return;
    };
    let used = ((1.0 - left) * 100.0).clamp(0.0, 100.0);
    let resets_at = b["resetTime"].as_str().and_then(parse_iso8601).filter(|&t| t > 0).unwrap_or(0);
    r.add(key, Window::pct(used, resets_at));
    if key == WEEKLY && r.label(WEEKLY).is_none() {
        r.labels.push(Label { key: WEEKLY.to_owned(), name: Some("Gemini models (weekly)".into()), ..Default::default() });
    }
}

/// Parses `v1internal:retrieveUserQuotaSummary`: reads `groups[].buckets[]`
/// (or deprecated top-level `buckets[]` when `groups` is absent) for Gemini
/// and partner weekly + 5-hour pools.
fn parse_quota_summary(v: &Value, now: i64) -> Option<Reading> {
    let mut r = Reading::new(now);
    let groups = v.get("groups").or_else(|| v.pointer("/quotaSummary/groups")).and_then(Value::as_array);
    if let Some(groups) = groups {
        for group in groups {
            let gname = group["displayName"].as_str().unwrap_or("").to_ascii_lowercase();
            for b in group.get("buckets").and_then(Value::as_array).into_iter().flatten() {
                add_summary_bucket(&mut r, b, &gname);
            }
        }
    }
    if r.windows.is_empty()
        && let Some(buckets) = v.get("buckets").and_then(Value::as_array)
    {
        for b in buckets {
            add_summary_bucket(&mut r, b, "");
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
        // A model row whose window already reset is stale; it must not hide a
        // current row of the same pool.
        if reset <= now {
            continue;
        }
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

/// Combines `retrieveUserQuotaSummary` with `fetchAvailableModels` when the
/// fallback ran (missing `gemini`, untouched 5-hour bucket without `resetTime`,
/// or summary failure). Weekly windows come only from the summary. A 5-hour pool
/// with a future reset in `pools` fills a missing pool, replaces a summary window
/// without a future reset (missing or passed), and wins when it reports more
/// usage. It is always taken whole: usage and reset stay one pair, so an
/// exhausted summary window with no reset never borrows the pool's reset.
fn merge_quota(summary: Option<Reading>, pools: Option<Reading>, now: i64) -> Option<Reading> {
    let (mut r, pools) = match (summary, pools) {
        (Some(s), Some(p)) => (s, p),
        (s, p) => return s.or(p),
    };
    for key in [AG_GEMINI, AG_PARTNER] {
        let Some(live) = pools.get(key).filter(|w| w.resets_at > now) else { continue };
        match r.windows.iter_mut().find(|(k, _)| k == key) {
            Some((_, w)) => {
                if w.resets_at <= now || live.used > w.effective(now) {
                    *w = live;
                }
            }
            None => r.windows.push((key.to_owned(), live)),
        }
    }
    r.sort_known();
    Some(r)
}

/// `paidTier.name` ("Google AI Pro", "Google AI Ultra"), else `currentTier.name`.
fn plan(v: &Value) -> Option<String> {
    ["paidTier", "currentTier"].into_iter().find_map(|k| v[k]["name"].as_str().and_then(non_empty).map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_summary_weekly_and_5h() {
        let v: Value = serde_json::from_str(
            r#"{
                "groups": [
                    {
                        "displayName": "Gemini Models",
                        "buckets": [
                            {"bucketId": "gemini-weekly", "displayName": "Weekly Limit Remaining", "window": "weekly", "remainingFraction": 0.49, "resetTime": "1970-01-08T00:00:00Z"},
                            {"bucketId": "gemini-5h", "displayName": "Five Hour Limit Remaining", "window": "5h", "remainingFraction": 0.82, "resetTime": "1970-01-01T04:00:00Z"}
                        ]
                    },
                    {
                        "displayName": "Claude and GPT models",
                        "buckets": [
                            {"bucketId": "3p-weekly", "displayName": "Weekly Limit Remaining", "window": "weekly", "remainingFraction": 1},
                            {"bucketId": "3p-5h", "displayName": "Five Hour Limit Remaining", "window": "5h", "remainingFraction": 1},
                            {"bucketId": "3p-extra", "displayName": "Disabled", "disabled": true, "window": "weekly", "remainingFraction": 0.5},
                            {"bucketId": "gemini-credits", "displayName": "Credits", "window": "weekly", "remainingAmount": "100"}
                        ]
                    }
                ]
            }"#,
        )
        .unwrap();
        let r = parse_quota_summary(&v, 0).unwrap();
        assert_eq!(r.windows.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), [WEEKLY, AG_GEMINI, AG_PARTNER, AG_PARTNER_WEEKLY]);
        let wk = r.get(WEEKLY).unwrap();
        assert!((wk.used - 51.0).abs() < 1e-6);
        assert_eq!(wk.resets_at, 604_800);
        assert_eq!(r.label(WEEKLY).and_then(|l| l.name.as_deref()), Some("Gemini models (weekly)"));
        let g5 = r.get(AG_GEMINI).unwrap();
        assert!((g5.used - 18.0).abs() < 1e-6);
        assert_eq!(g5.resets_at, 14_400);
        assert_eq!(r.get(AG_PARTNER), Some(Window::pct(0.0, 0)));
        assert_eq!(r.get(AG_PARTNER_WEEKLY), Some(Window::pct(0.0, 0)));

        // Exhausted bucket with omitted remainingFraction -> 100% used.
        let exhausted: Value = serde_json::from_str(
            r#"{"groups":[{"displayName":"Gemini Models","buckets":[
                {"bucketId":"gemini-5h","displayName":"Five Hour Limit Remaining","window":"5h","resetTime":"1970-01-01T05:00:00Z"}
            ]}]}"#,
        )
        .unwrap();
        let r_ex = parse_quota_summary(&exhausted, 0).unwrap();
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
    fn merge_fills_missing_5h_and_resets() {
        let now = 1_000;
        // Untouched gemini-5h omits resetTime: pools fills the future reset while keeping weekly.
        let summary = reading(&[(WEEKLY, 51.0, 605_800), (AG_GEMINI, 0.0, 0), (AG_PARTNER, 0.0, 0)]);
        let pools = reading(&[(AG_GEMINI, 0.0, 19_000), (AG_PARTNER, 0.0, 19_000)]);
        let r = merge_quota(Some(summary), Some(pools), now).unwrap();
        assert_eq!(r.get(WEEKLY), Some(Window::pct(51.0, 605_800)));
        assert_eq!(r.get(AG_GEMINI), Some(Window::pct(0.0, 19_000)));
        assert_eq!(r.get(AG_PARTNER), Some(Window::pct(0.0, 19_000)));

        // Summary missing Gemini Models (e.g. future server version gate): pools adds gemini 5h, weekly stays absent.
        let summary = reading(&[(AG_PARTNER, 0.0, 0), (AG_PARTNER_WEEKLY, 0.0, 0)]);
        let pools = reading(&[(AG_GEMINI, 17.5, 4_300), (AG_PARTNER, 0.0, 19_000)]);
        let r = merge_quota(Some(summary), Some(pools), now).unwrap();
        assert_eq!(r.get(WEEKLY), None);
        assert_eq!(r.get(AG_GEMINI), Some(Window::pct(17.5, 4_300)));

        // A pool whose reset has passed is stale and ignored.
        let summary = reading(&[(AG_GEMINI, 0.0, 19_000)]);
        let pools = reading(&[(AG_GEMINI, 34.3, 900)]);
        assert_eq!(merge_quota(Some(summary), Some(pools), now).unwrap().get(AG_GEMINI), Some(Window::pct(0.0, 19_000)));

        // A summary window whose reset has passed takes the fresh pool as a pair,
        // never the old usage with the new reset (100% would read as exhausted).
        let summary = reading(&[(AG_GEMINI, 100.0, 900)]);
        let pools = reading(&[(AG_GEMINI, 0.0, 19_000)]);
        assert_eq!(merge_quota(Some(summary), Some(pools), now).unwrap().get(AG_GEMINI), Some(Window::pct(0.0, 19_000)));
        let summary = reading(&[(AG_GEMINI, 100.0, 900)]);
        let pools = reading(&[(AG_GEMINI, 0.5, 19_000)]);
        assert_eq!(merge_quota(Some(summary), Some(pools), now).unwrap().get(AG_GEMINI), Some(Window::pct(0.5, 19_000)));
        // An exhausted summary window with no reset (fraction and resetTime both
        // omitted) also takes the pool whole instead of borrowing its reset.
        let summary = reading(&[(AG_GEMINI, 100.0, 0)]);
        let pools = reading(&[(AG_GEMINI, 0.0, 19_000)]);
        assert_eq!(merge_quota(Some(summary), Some(pools), now).unwrap().get(AG_GEMINI), Some(Window::pct(0.0, 19_000)));
        // A current summary window with more usage keeps its own pair.
        let summary = reading(&[(AG_GEMINI, 40.0, 18_000)]);
        let pools = reading(&[(AG_GEMINI, 30.0, 19_000)]);
        assert_eq!(merge_quota(Some(summary), Some(pools), now).unwrap().get(AG_GEMINI), Some(Window::pct(40.0, 18_000)));

        // Either endpoint alone.
        let summary = reading(&[(WEEKLY, 51.0, 605_800), (AG_GEMINI, 18.0, 19_000)]);
        assert_eq!(merge_quota(Some(summary.clone()), None, now).unwrap().windows, summary.windows);
        let pools = reading(&[(AG_GEMINI, 34.3, 4_300), (AG_PARTNER, 0.0, 19_000)]);
        assert_eq!(merge_quota(None, Some(pools.clone()), now).unwrap().windows, pools.windows);
        assert!(merge_quota(None, None, now).is_none());
    }

    fn cand_in(token: &str, project: Option<&str>, email: Option<&str>) -> Candidate {
        Candidate { token: token.into(), email: email.map(Into::into), expiry: None, project: project.map(Into::into) }
    }

    #[test]
    fn rejected_sign_ins_go_last_and_recover() {
        let cand = |t: &str| cand_in(t, None, None);
        let req = |t: &str| request_fingerprint(t, None);
        let order = |r: &[(Candidate, u64)]| r.iter().map(|(c, _)| c.token.clone()).collect::<Vec<_>>();
        let mut rejected = vec![req("a"), req("gone")];
        let r = rotate_rejected(vec![cand("a"), cand("b"), cand("c")], &mut rejected);
        assert_eq!(order(&r), ["b", "c", "a"]);
        assert_eq!(rejected, [req("a")]);
        // Every sign-in rejected: all get a fresh try in expiry order.
        let mut rejected = vec![req("a"), req("b")];
        let r = rotate_rejected(vec![cand("a"), cand("b")], &mut rejected);
        assert_eq!(order(&r), ["a", "b"]);
        assert!(rejected.is_empty());
    }

    #[test]
    fn one_token_with_several_projects_rotates_per_project() {
        let projects = |r: &[(Candidate, u64)]| r.iter().map(|(c, _)| c.project.clone()).collect::<Vec<_>>();
        let all = || vec![cand_in("tok", Some("p1"), None), cand_in("tok", Some("p2"), None), cand_in("tok", None, None)];
        let mut rejected = vec![request_fingerprint("tok", Some("p1"))];
        let r = rotate_rejected(all(), &mut rejected);
        assert_eq!(projects(&r), [Some("p2".into()), None, Some("p1".into())]);
        let mut rejected = vec![request_fingerprint("tok", Some("p1")), request_fingerprint("tok", Some("p2"))];
        let r = rotate_rejected(all(), &mut rejected);
        assert_eq!(projects(&r), [None, Some("p1".into()), Some("p2".into())]);
        assert_ne!(request_fingerprint("tok", None), request_fingerprint("tok", Some("p1")));
    }

    #[test]
    fn identical_requests_are_merged() {
        let r = dedup_requests(vec![
            cand_in("tok", Some("p1"), None),
            cand_in("tok", Some("p2"), None),
            cand_in("tok", Some("p1"), Some("a@x.com")),
            cand_in("other", Some("p1"), None),
        ]);
        let got: Vec<_> = r.iter().map(|c| (c.token.as_str(), c.project.as_deref(), c.email.as_deref())).collect();
        // The account name also reaches the token's other project; another token never gets it.
        assert_eq!(got, [("tok", Some("p1"), Some("a@x.com")), ("tok", Some("p2"), Some("a@x.com")), ("other", Some("p1"), None)]);
    }

    #[test]
    fn plan_follows_its_account() {
        let checked = |plan: &str, owner: Option<u64>, email: &str| Profile {
            email: Some(email.into()),
            plan: Some(plan.into()),
            plan_checked: true,
            plan_owner: owner,
            ..Profile::default()
        };
        // Same account, refreshed token: plan kept, no new plan request.
        let mut p = checked("Google AI Ultra", Some(fingerprint("a@x.com")), "a@x.com");
        adopt_account(&mut p, Some("A@x.com"), fingerprint("token-a-v2"));
        assert_eq!((p.plan.as_deref(), p.plan_checked), (Some("Google AI Ultra"), true));
        // Another account: the old plan is dropped until its own plan answers,
        // and the new account's name replaces the old one.
        adopt_account(&mut p, Some("b@x.com"), fingerprint("token-b"));
        assert_eq!((p.plan.as_deref(), p.plan_checked, p.email.as_deref()), (None, false, Some("b@x.com")));
        // Seeded from the cache: kept for the cached account only.
        let mut p = checked("Google AI Ultra", None, "a@x.com");
        adopt_account(&mut p, Some("a@x.com"), fingerprint("token-a"));
        assert_eq!(p.plan.as_deref(), Some("Google AI Ultra"));
        let mut p = checked("Google AI Ultra", None, "a@x.com");
        adopt_account(&mut p, None, fingerprint("token-c"));
        assert_eq!(p.plan, None);
        // The same anonymous sign-in moving to another project keeps its plan:
        // the plan follows the sign-in, not the project.
        let mut p = checked("Google AI Ultra", Some(fingerprint("tok")), "");
        p.email = None;
        adopt_account(&mut p, None, fingerprint("tok"));
        assert_eq!((p.plan.as_deref(), p.plan_checked), (Some("Google AI Ultra"), true));
        // Blank account names are no account: two sign-ins with "" stay apart,
        // and a blank cached name never matches.
        let mut p = checked("Google AI Ultra", Some(fingerprint("token-a")), "");
        adopt_account(&mut p, Some("  "), fingerprint("token-b"));
        assert_eq!((p.plan.as_deref(), p.plan_checked, p.email.as_deref()), (None, false, None));
        let mut p = checked("Google AI Ultra", None, " ");
        adopt_account(&mut p, Some(""), fingerprint("token-a"));
        assert_eq!(p.plan, None);
        let cached = Reading { email: Some("  ".into()), plan: Some("".into()), ..Reading::new(0) };
        let p = Profile::from_cache(Some(&cached));
        assert_eq!((p.email, p.plan), (None, None));
    }

    #[test]
    fn one_token_is_one_account_across_projects() {
        let held = |email: Option<&str>, owner: u64| Profile {
            email: email.map(Into::into),
            plan: Some("Google AI Ultra".into()),
            plan_checked: true,
            plan_owner: Some(owner),
            plan_token: Some(fingerprint("tokA")),
            ..Profile::default()
        };
        fn kept(p: &Profile) -> (Option<&str>, bool, Option<&str>) {
            (p.plan.as_deref(), p.plan_checked, p.email.as_deref())
        }
        // Named copy (p1) then the same token's unnamed copy (p2): name and plan stay.
        let mut p = held(Some("a@x.com"), fingerprint("a@x.com"));
        adopt_account(&mut p, None, fingerprint("tokA"));
        assert_eq!(kept(&p), (Some("Google AI Ultra"), true, Some("a@x.com")));
        // Unnamed first, then the same token named: the name is added, the plan stays.
        let mut p = held(None, fingerprint("tokA"));
        adopt_account(&mut p, Some("a@x.com"), fingerprint("tokA"));
        assert_eq!(kept(&p), (Some("Google AI Ultra"), true, Some("a@x.com")));
        assert_eq!(p.plan_owner, Some(fingerprint("a@x.com")));
        // The same token now naming another account: a different account.
        let mut p = held(Some("a@x.com"), fingerprint("a@x.com"));
        adopt_account(&mut p, Some("b@x.com"), fingerprint("tokA"));
        assert_eq!(kept(&p), (None, false, Some("b@x.com")));
        // Another anonymous token, or another token after a named one: cleared.
        let mut p = held(None, fingerprint("tokA"));
        adopt_account(&mut p, None, fingerprint("tokB"));
        assert_eq!(kept(&p), (None, false, None));
        let mut p = held(Some("a@x.com"), fingerprint("a@x.com"));
        adopt_account(&mut p, None, fingerprint("tokB"));
        assert_eq!(kept(&p), (None, false, None));
    }

    #[test]
    fn a_token_shares_its_account_name_across_projects() {
        let r = dedup_requests(vec![
            cand_in("tokA", Some("p1"), None),
            cand_in("tokA", Some("p2"), Some("a@x.com")),
            cand_in("tokB", Some("p1"), None),
        ]);
        let got: Vec<_> = r.iter().map(|c| (c.token.as_str(), c.project.as_deref(), c.email.as_deref())).collect();
        assert_eq!(got, [("tokA", Some("p1"), Some("a@x.com")), ("tokA", Some("p2"), Some("a@x.com")), ("tokB", Some("p1"), None)]);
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
        // A row whose window already reset is stale and never hides a current one.
        let r = parse_models(&v, 18_000).unwrap();
        assert_eq!(r.get(AG_GEMINI), None);
        assert_eq!(r.get(AG_PARTNER), Some(Window::pct(0.0, 18_060)));
        let v: Value = serde_json::from_str(
            r#"{"models":{
                "gemini-3-flash":{"quotaInfo":{"remainingFraction":0.6,"resetTime":"1970-01-01T05:00:00Z"}},
                "gemini-2.5-pro":{"quotaInfo":{"remainingFraction":0,"resetTime":"1970-01-01T00:00:10Z"}}}}"#,
        )
        .unwrap();
        assert_eq!(parse_models(&v, 100).unwrap().get(AG_GEMINI), Some(Window::pct(40.0, 18_000)));
        let p: Value = serde_json::from_str(r#"{"currentTier":{"name":"Antigravity"},"paidTier":{"name":"Google AI Pro"}}"#).unwrap();
        assert_eq!(plan(&p).as_deref(), Some("Google AI Pro"));
    }
}

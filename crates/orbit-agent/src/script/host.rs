//! Host helpers exposed to the embedded QuickJS-NG script runtime (`fs`, `skill`, `env`, `cwd`).

use std::{fs, path::Path};

use serde_json::{json, Value};

use crate::skills_store;

/// Dispatches filesystem operations requested by JavaScript (`__orbit_fs`).
///
/// Always returns a JSON string of the form:
/// - `{"ok": true, "value": ...}` on success
/// - `{"ok": false, "error": "..."}` on failure
fn host_reply(res: Result<Value, String>) -> String {
    match res {
        Ok(value) => json!({ "ok": true, "value": value }).to_string(),
        Err(error) => json!({ "ok": false, "error": error }).to_string(),
    }
}

pub fn handle_fs(op: &str, args_json: &str) -> String {
    host_reply(handle_fs_inner(op, args_json))
}

fn handle_fs_inner(op: &str, args_json: &str) -> Result<Value, String> {
    let args: Value = serde_json::from_str(args_json)
        .map_err(|e| format!("Invalid JSON arguments for fs.{op}: {e}"))?;

    let req_path = || -> Result<&str, String> {
        args.get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("fs.{op} requires a string \"path\" argument"))
    };

    match op {
        "readText" => {
            let path = req_path()?;
            let text =
                fs::read_to_string(path).map_err(|e| format!("fs.readText({path:?}): {e}"))?;
            Ok(Value::String(text))
        }
        "writeText" => {
            let path = req_path()?;
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| "fs.writeText requires a string \"content\" argument".to_string())?;
            ensure_parent_dir(Path::new(path))
                .map_err(|e| format!("fs.writeText({path:?}): {e}"))?;
            fs::write(path, content).map_err(|e| format!("fs.writeText({path:?}): {e}"))?;
            Ok(Value::Null)
        }
        "readJson" => {
            let path = req_path()?;
            let text =
                fs::read_to_string(path).map_err(|e| format!("fs.readJson({path:?}): {e}"))?;
            let parsed: Value = serde_json::from_str(&text)
                .map_err(|e| format!("fs.readJson({path:?}) invalid JSON: {e}"))?;
            Ok(parsed)
        }
        "writeJson" => {
            let path = req_path()?;
            let value = args
                .get("value")
                .ok_or_else(|| "fs.writeJson requires a \"value\" argument".to_string())?;
            let pretty = args.get("pretty").and_then(Value::as_bool).unwrap_or(true);
            let serialized = if pretty {
                serde_json::to_string_pretty(value)
            } else {
                serde_json::to_string(value)
            }
            .map_err(|e| format!("fs.writeJson({path:?}) serialize error: {e}"))?;
            ensure_parent_dir(Path::new(path))
                .map_err(|e| format!("fs.writeJson({path:?}): {e}"))?;
            fs::write(path, serialized).map_err(|e| format!("fs.writeJson({path:?}): {e}"))?;
            Ok(Value::Null)
        }
        "exists" => {
            let path = req_path()?;
            Ok(Value::Bool(Path::new(path).exists()))
        }
        "mkdir" => {
            let path = req_path()?;
            fs::create_dir_all(path).map_err(|e| format!("fs.mkdir({path:?}): {e}"))?;
            Ok(Value::Null)
        }
        "list" => {
            let path = req_path()?;
            let entries = fs::read_dir(path).map_err(|e| format!("fs.list({path:?}): {e}"))?;
            let mut names: Vec<String> = Vec::new();
            for entry in entries {
                let entry = entry.map_err(|e| format!("fs.list({path:?}): {e}"))?;
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
            names.sort();
            Ok(Value::Array(names.into_iter().map(Value::String).collect()))
        }
        other => Err(format!("Unknown fs operation: {other}")),
    }
}

fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

/// Reads an environment variable by name.
pub fn get_env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// Returns the current working directory as a UTF-8 lossy string.
pub fn get_cwd() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Dispatches skill store operations requested by JavaScript (`__orbit_skill`).
///
/// Always returns a JSON string of the form:
/// - `{"ok": true, "value": ...}` on success
/// - `{"ok": false, "error": "..."}` on failure
pub fn handle_skill(op: &str, args_json: &str) -> String {
    host_reply(handle_skill_inner(op, args_json))
}

/// Dispatches outbound webhook delivery requested by JavaScript (`__orbit_deliver`).
pub fn handle_deliver(args_json: &str) -> String {
    host_reply(handle_deliver_inner(args_json))
}

fn handle_deliver_inner(args_json: &str) -> Result<Value, String> {
    let args: Value = serde_json::from_str(args_json)
        .map_err(|e| format!("Invalid JSON arguments for orbit.deliver: {e}"))?;
    let url = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "orbit.deliver requires a string \"url\" argument".to_string())?
        .to_string();
    let payload = args.get("payload").cloned().unwrap_or(Value::Null);
    let mut headers = Vec::new();
    if let Some(h) = args.get("headers") {
        if let Some(obj) = h.as_object() {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    headers.push((k.clone(), s.to_string()));
                } else {
                    headers.push((k.clone(), v.to_string()));
                }
            }
        } else if let Some(arr) = h.as_array() {
            for item in arr {
                if let Some(pair) = item.as_array() {
                    if pair.len() == 2 {
                        if let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str()) {
                            headers.push((k.to_string(), v.to_string()));
                        }
                    }
                }
            }
        }
    }
    let secret = args
        .get("secret")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(crate::webhook::DEFAULT_TIMEOUT_MS);
    let max_retries = args
        .get("max_retries")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(crate::webhook::DEFAULT_MAX_RETRIES);

    let receipt = crate::webhook::deliver_webhook(&crate::webhook::WebhookRequest {
        url,
        payload,
        headers,
        secret,
        timeout_ms,
        max_retries,
    })?;
    serde_json::to_value(receipt).map_err(|e| format!("Failed to serialize receipt: {e}"))
}

fn handle_skill_inner(op: &str, args_json: &str) -> Result<Value, String> {
    let args: Value = serde_json::from_str(args_json)
        .map_err(|e| format!("Invalid JSON arguments for skill.{op}: {e}"))?;

    let req_name = || -> Result<&str, String> {
        args.get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("skill.{op} requires a string \"name\" argument"))
    };

    match op {
        "load" => {
            let name = req_name()?;
            let loaded = skills_store::load_skill(name)?;
            Ok(loaded.to_json())
        }
        "save" => {
            let name = req_name()?;
            let code = args
                .get("code")
                .and_then(Value::as_str)
                .ok_or_else(|| "skill.save requires a string \"code\" argument".to_string())?;
            let description = args
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let domains: Vec<String> = args
                .get("domains")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let kind = match args.get("kind").and_then(Value::as_str) {
                Some(raw) if !raw.trim().is_empty() => skills_store::SkillKind::parse(raw)?,
                _ => skills_store::SkillKind::General,
            };
            let entry =
                skills_store::save_skill_with_kind(name, code, description, &domains, kind)?;
            Ok(entry.to_json())
        }
        "list" => {
            let list = skills_store::list_skills()?;
            Ok(Value::Array(list.iter().map(|e| e.to_json()).collect()))
        }
        "remove" => {
            let name = req_name()?;
            let removed = skills_store::remove_skill(name)?;
            Ok(json!({ "name": name, "removed": removed }))
        }
        other => Err(format!("Unknown skill operation: {other}")),
    }
}

const HELP_TOPICS_INDEX: &str = "\
Sedna Script SDK Topics:
  guide     This build's browser workflow, examples and handoff instructions
  all       Full TypeScript SDK declaration (default)
  more      The less common API the `script` tool description leaves out
  orbit     Top-level orbit.* namespace
  page      Page class methods
  nav       open, tabs, page, goto, back, forward, reload, close
  input     snapshot, diff, read, click, type, fill, select, batch, locator, press, mouse, dragAndDrop, upload, scroll, paste
  wait      wait, waitForText, waitForUrl, waitForSelector, waitForFunction, waitForNetworkIdle, waitForLoad, waitForDownload, watch, sleep
  network   fetch, fetchAll, console, network, apis, networkBody, exportHar, blockUrls, mockRoute, clearNetworkRules, cdp, webmcp
  cookies   cookies, setCookies, deleteCookies, clearCookies, exportStorageState, importStorageState, cookiesDomains
  fs        fs.readText, writeText, readJson, writeJson, exists, mkdir, list
  skills    orbit.skill, orbit.skills
  space     spaces, space, split, pins, history, extensions, downloads, switchSpace, takeOver, handOff, waitForControl, task, release
  auth      orbit.auth, p.auth, p.authState, p.ensureAuth
  collect   orbit.context, orbit.collect
  deliver   orbit.deliver (HMAC-SHA256 JSON webhook)
  globals   findRef, findRefs, sleep, fs, env, cwd, console, URL, OrbitError
Pass any topic or substring to orbit.help(topic).";

/// Returns the embedded guide or SDK reference for `orbit.help(topic?)`.
pub fn handle_help(topic: &str) -> String {
    let trimmed = topic.trim();
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "" | "all" | "full" | "sdk" => super::SDK_DTS.to_string(),
        "guide" => crate::skill::skill_markdown(),
        "topics" | "index" | "list" => HELP_TOPICS_INDEX.to_string(),
        "more" | "rest" | "extra" => super::SDK_DTS_MORE.to_string(),
        "orbit" => extract_dts_block("declare const orbit: {", "};"),
        "page" => extract_dts_block("declare class Page {", "}"),
        "fs" | "files" => extract_dts_block("declare const fs: {", "};"),
        "nav" | "navigation" => match_dts_lines(&[
            "open(", "tabs(", "page(", "goto(", "back(", "forward(", "reload(", "close(",
        ]),
        "input" | "dom" | "actions" => match_dts_lines(&[
            "snapshot(",
            "diff(",
            "read(",
            "click(",
            "hover(",
            "type(",
            "fill(",
            "select(",
            "batch(",
            "locator(",
            "press(",
            "keyDown(",
            "keyUp(",
            "mouse(",
            "mouseClick(",
            "mouseMove(",
            "mouseDown(",
            "mouseUp(",
            "mouseWheel(",
            "dragAndDrop(",
            "upload(",
            "setFiles(",
            "scroll(",
            "paste(",
            "findRef(",
            "findRefs(",
        ]),
        "wait" | "watch" => match_dts_lines(&[
            "wait(",
            "waitForText(",
            "waitForUrl(",
            "waitForSelector(",
            "waitForFunction(",
            "waitForNetworkIdle(",
            "waitForLoad(",
            "waitForDownload(",
            "watch(",
            "sleep(",
        ]),
        "network" | "net" | "fetch" | "cdp" => match_dts_lines(&[
            "fetch(",
            "fetchAll(",
            "console(",
            "network(",
            "apis(",
            "networkBody(",
            "exportHar(",
            "blockUrls(",
            "mockRoute(",
            "clearNetworkRules(",
            "cdp(",
            "webmcp:",
        ]),
        "cookies" | "storage" => match_dts_lines(&[
            "cookies(",
            "setCookies(",
            "deleteCookies(",
            "clearCookies(",
            "exportStorageState(",
            "importStorageState(",
            "cookiesDomains(",
        ]),
        "auth" | "vault" => match_dts_lines(&["auth:", "authState(", "ensureAuth("]),
        "collect" | "context" => match_dts_lines(&["context(", "collect(", "cookiesDomains("]),
        "deliver" | "webhook" => match_dts_lines(&["deliver("]),
        "skills" | "skill" => match_dts_lines(&["skill(", "skills:"]),
        "space" | "spaces" | "handoff" | "control" => match_dts_lines(&[
            "spaces(",
            "space(",
            "split(",
            "pins(",
            "history(",
            "extensions(",
            "downloads(",
            "switchSpace(",
            "takeOver(",
            "handOff(",
            "waitForControl(",
            "task(",
            "release(",
        ]),
        "globals" => match_dts_lines(&[
            "findRef(",
            "findRefs(",
            "sleep(",
            "declare const fs:",
            "readText(",
            "writeJson(",
            "env(",
            "cwd(",
            "// Globals:",
        ]),
        _ => {
            let matches = super::SDK_DTS
                .lines()
                .filter(|line| line.to_ascii_lowercase().contains(&lower))
                .collect::<Vec<_>>();
            if matches.is_empty() {
                format!("No SDK declarations matching {trimmed:?}.\n\n{HELP_TOPICS_INDEX}")
            } else {
                matches.join("\n")
            }
        }
    }
}

/// Every block that opens with `start_prefix` (the core declaration and its
/// continuation in the rest), each up to its `end_line`.
fn extract_dts_block(start_prefix: &str, end_line: &str) -> String {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in super::SDK_DTS.lines() {
        if !in_block {
            if line.trim_start().starts_with(start_prefix) {
                in_block = true;
                out.push(line);
            }
        } else {
            out.push(line);
            if line.trim() == end_line {
                in_block = false;
            }
        }
    }
    out.join("\n")
}

fn match_dts_lines(needles: &[&str]) -> String {
    super::SDK_DTS
        .lines()
        .filter(|line| needles.iter().any(|needle| line.contains(needle)))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "orbit-script-host-{label}-{}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn parse_res(raw: &str) -> Value {
        serde_json::from_str(raw).unwrap()
    }

    #[test]
    fn fs_ops_round_trip() {
        let tmp = TempDir::new("roundtrip");
        let nested_txt = tmp.0.join("sub/dir/hello.txt");
        let nested_json = tmp.0.join("sub/data.json");
        let extra_dir = tmp.0.join("a/b/c");

        // exists -> false initially
        let res = parse_res(&handle_fs(
            "exists",
            &json!({ "path": nested_txt.to_str().unwrap() }).to_string(),
        ));
        assert_eq!(res, json!({ "ok": true, "value": false }));

        // writeText creates parent dirs
        let res = parse_res(&handle_fs(
            "writeText",
            &json!({ "path": nested_txt.to_str().unwrap(), "content": "hello orbit" }).to_string(),
        ));
        assert_eq!(res["ok"], json!(true));

        // exists -> true
        let res = parse_res(&handle_fs(
            "exists",
            &json!({ "path": nested_txt.to_str().unwrap() }).to_string(),
        ));
        assert_eq!(res, json!({ "ok": true, "value": true }));

        // readText
        let res = parse_res(&handle_fs(
            "readText",
            &json!({ "path": nested_txt.to_str().unwrap() }).to_string(),
        ));
        assert_eq!(res, json!({ "ok": true, "value": "hello orbit" }));

        // writeJson + readJson
        let payload = json!({ "count": 42, "tags": ["a", "b"] });
        let res = parse_res(&handle_fs(
            "writeJson",
            &json!({
                "path": nested_json.to_str().unwrap(),
                "value": payload,
                "pretty": true
            })
            .to_string(),
        ));
        assert_eq!(res["ok"], json!(true));

        let res = parse_res(&handle_fs(
            "readJson",
            &json!({ "path": nested_json.to_str().unwrap() }).to_string(),
        ));
        assert_eq!(res, json!({ "ok": true, "value": payload }));

        // mkdir
        let res = parse_res(&handle_fs(
            "mkdir",
            &json!({ "path": extra_dir.to_str().unwrap() }).to_string(),
        ));
        assert_eq!(res["ok"], json!(true));
        assert!(extra_dir.is_dir());

        // list (sorted)
        let res = parse_res(&handle_fs(
            "list",
            &json!({ "path": tmp.0.join("sub").to_str().unwrap() }).to_string(),
        ));
        assert_eq!(res, json!({ "ok": true, "value": ["data.json", "dir"] }));

        // unknown op -> ok: false
        let res = parse_res(&handle_fs("nope", "{}"));
        assert_eq!(res["ok"], json!(false));
        assert!(res["error"]
            .as_str()
            .unwrap()
            .contains("Unknown fs operation"));
    }

    #[test]
    fn env_and_cwd_work() {
        assert!(!get_cwd().is_empty());
        assert_eq!(get_env("ORBIT_NONEXISTENT_ENV_VAR_XYZ_999"), None);
    }

    #[test]
    fn skill_ops_round_trip() {
        let tmp = TempDir::new("skills");
        let prev = std::env::var_os("ORBIT_SKILLS_DIR");
        unsafe {
            std::env::set_var("ORBIT_SKILLS_DIR", &tmp.0);
        }

        let res = parse_res(&handle_skill(
            "save",
            &json!({
                "name": "host-test",
                "code": "return params.x + 1;",
                "description": "Adds one",
                "domains": ["example.com"],
                "kind": "api"
            })
            .to_string(),
        ));
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["value"]["name"], json!("host-test"));
        assert_eq!(res["value"]["kind"], json!("api"));

        let res = parse_res(&handle_skill(
            "load",
            &json!({ "name": "host-test" }).to_string(),
        ));
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["value"]["code"], json!("return params.x + 1;"));

        let res = parse_res(&handle_skill("list", "{}"));
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["value"].as_array().unwrap().len(), 1);

        let res = parse_res(&handle_skill(
            "remove",
            &json!({ "name": "host-test" }).to_string(),
        ));
        assert_eq!(
            res,
            json!({ "ok": true, "value": { "name": "host-test", "removed": true } })
        );

        let res = parse_res(&handle_skill("bogus", "{}"));
        assert_eq!(res["ok"], json!(false));

        match prev {
            Some(v) => unsafe { std::env::set_var("ORBIT_SKILLS_DIR", v) },
            None => unsafe { std::env::remove_var("ORBIT_SKILLS_DIR") },
        }
    }

    #[test]
    fn help_returns_full_sdk_topics_aliases_and_substring_fallback() {
        let full = handle_help("");
        assert_eq!(full, super::super::SDK_DTS);
        assert_eq!(handle_help("all"), full);
        assert_eq!(handle_help("full"), full);
        assert_eq!(handle_help("sdk"), full);

        let topics = handle_help("topics");
        assert!(topics.contains("guide"));
        assert_eq!(handle_help("guide"), crate::skill::skill_markdown());
        assert!(topics.contains("orbit"));
        assert!(topics.contains("page"));
        assert_eq!(handle_help("index"), topics);
        assert_eq!(handle_help("list"), topics);

        assert!(handle_help("orbit").contains("declare const orbit:"));
        assert!(handle_help("page").contains("declare class Page"));
        // A topic block takes its continuation from the less common part too.
        assert!(handle_help("page").contains("mouseWheel("));
        assert!(handle_help("orbit").contains("extensions("));
        assert_eq!(handle_help("more"), super::super::SDK_DTS_MORE);
        assert!(!super::super::SDK_DTS_MORE.contains("fill(fields"));
        assert!(handle_help("nav").contains("goto(url: string)"));
        assert!(handle_help("navigation").contains("open(url: string"));
        assert!(handle_help("input").contains("click("));
        assert!(handle_help("wait").contains("waitForSelector("));
        assert!(handle_help("network").contains("exportHar("));
        assert!(handle_help("cookies").contains("importStorageState("));
        assert!(handle_help("fs").contains("writeJson("));
        assert!(handle_help("skills").contains("skills:"));
        assert!(handle_help("space").contains("waitForControl("));
        assert!(handle_help("globals").contains("findRef("));

        let sub = handle_help("WebMCP");
        assert!(sub.contains("webmcp:"));

        let miss = handle_help("definitely_not_in_sdk_xyz");
        assert!(miss.contains("No SDK declarations matching"));
        assert!(miss.contains("Sedna Script SDK Topics:"));
    }
}

//! Host helpers exposed to the embedded QuickJS-NG script runtime (`fs`, `skill`, `env`, `cwd`).

use std::{fs, path::Path};

use serde_json::{json, Value};

use crate::skills_store;

/// Dispatches filesystem operations requested by JavaScript (`__orbit_fs`).
///
/// Always returns a JSON string of the form:
/// - `{"ok": true, "value": ...}` on success
/// - `{"ok": false, "error": "..."}` on failure
pub fn handle_fs(op: &str, args_json: &str) -> String {
    match handle_fs_inner(op, args_json) {
        Ok(value) => json!({ "ok": true, "value": value }).to_string(),
        Err(error) => json!({ "ok": false, "error": error }).to_string(),
    }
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
    match handle_skill_inner(op, args_json) {
        Ok(value) => json!({ "ok": true, "value": value }).to_string(),
        Err(error) => json!({ "ok": false, "error": error }).to_string(),
    }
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
            let entry = skills_store::save_skill(name, code, description, &domains)?;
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
                "domains": ["example.com"]
            })
            .to_string(),
        ));
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["value"]["name"], json!("host-test"));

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
}

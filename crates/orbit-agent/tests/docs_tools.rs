//! The docs quote the MCP tool count and list every tool; `TOOLS` is the source of truth.

use std::{fs, path::Path};

use orbit_agent::tools::{SLIM_TOOL_NAMES, TOOLS};

const DOCS: &[&str] = &["README.md", "AGENTS.md", "docs/agents.md"];

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Every number written as "N tools" or "N MCP tools".
fn quoted_counts(text: &str) -> Vec<usize> {
    let words: Vec<&str> = text.split_whitespace().collect();
    words
        .iter()
        .enumerate()
        .filter_map(|(i, word)| {
            let n: usize = word.trim_start_matches(['(', '`']).parse().ok()?;
            let next = words.get(i + 1)?;
            let noun = if *next == "MCP" {
                words.get(i + 2)?
            } else {
                next
            };
            noun.starts_with("tools").then_some(n)
        })
        .collect()
}

#[test]
fn docs_quote_the_real_tool_count() {
    for doc in DOCS {
        for n in quoted_counts(&read(doc)) {
            assert_eq!(
                n,
                TOOLS.len(),
                "{doc} says {n} tools; crates/orbit-agent/src/tools.rs has {}",
                TOOLS.len()
            );
        }
    }
}

#[test]
fn agents_doc_describes_every_tool() {
    let doc = read("docs/agents.md");
    let missing: Vec<&str> = TOOLS
        .iter()
        .map(|t| t.name)
        .filter(|name| !doc.contains(&format!("`{name}`")))
        .collect();
    assert!(
        missing.is_empty(),
        "docs/agents.md never names: {missing:?}"
    );
}

#[test]
fn quoted_counts_reads_both_phrasings() {
    assert_eq!(
        quoted_counts("(43 tools) and The 43 MCP tools, not 7-tool"),
        [43, 43]
    );
}

#[test]
fn docs_reference_onboarding_commands() {
    for doc in ["docs/agents.md", "README.md"] {
        let text = read(doc);
        for cmd in ["install-cli", "setup-mcp", "install-skill", "doctor"] {
            assert!(
                text.contains(cmd),
                "{doc} does not mention onboarding command `{cmd}`"
            );
        }
    }
}

#[test]
fn docs_quote_real_slim_and_micro_tool_counts() {
    let slim_label = format!("{}-tool", SLIM_TOOL_NAMES.len());
    for doc in ["README.md", "docs/agents.md"] {
        let text = read(doc);
        assert!(
            text.contains(&slim_label),
            "{doc} should document Slim mode as {slim_label}"
        );
        assert!(
            text.contains("1-tool"),
            "{doc} should document Micro mode as 1-tool"
        );
    }
    for doc in DOCS {
        let text = read(doc);
        assert!(
            !text.contains("7-tool"),
            "{doc} contains stale `7-tool` reference (Slim has {} tools)",
            SLIM_TOOL_NAMES.len()
        );
    }
}

#[test]
fn skill_and_sdk_stay_aligned_on_task_id_and_detach() {
    let skill = read("crates/orbit-agent/assets/SKILL.md");
    let sdk = read("crates/orbit-agent/src/script/sdk.d.ts");
    for needle in ["task_id", "detach", "set_warm"] {
        assert!(
            skill.contains(needle),
            "crates/orbit-agent/assets/SKILL.md missing `{needle}`"
        );
    }
    assert!(
        sdk.contains("task_id?: string"),
        "crates/orbit-agent/src/script/sdk.d.ts missing `task_id?: string` in orbit.open/orbit.task"
    );
    assert!(
        sdk.contains("task(") && sdk.contains("\"detach\""),
        "crates/orbit-agent/src/script/sdk.d.ts must declare orbit.task with `\"detach\"` action"
    );
}

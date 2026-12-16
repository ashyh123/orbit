#![cfg(feature = "script")]

use orbit_agent::{script::SDK_JS, skill::skill_markdown, tools::SCRIPT_DESCRIPTION};
use rquickjs::{CatchResultExt, Context, Promise, Runtime};
use serde_json::{json, Value};

fn examples(markdown: &str) -> impl Iterator<Item = &str> {
    markdown
        .split("```js\n")
        .skip(1)
        .map(|block| block.split_once("\n```").expect("unclosed JS example").0)
}

const BROWSER: &str = r#"
const effects = [];
if (scenario !== "lookup") globalThis.p = orbit.page("t1");
function __orbit_start(id, method, argsJson) {
    const args = JSON.parse(argsJson);
    let reply = {};
    if (method === "eval") {
        if (args.expression.includes("_resolveFormFields")) {
            reply.value = scenario === "missing"
                ? { missing: [{ field: "Email", why: "not found" }], submit: "css:#save" }
                : { fields: { Email: { kind: "text", locator: "css:#email" } }, submit: "css:#save" };
        } else if (args.expression.includes("_formFeedback")) {
            reply.value = scenario === "validation"
                ? { errors: ["Email already registered"] }
                : { status: ["Draft saved"] };
        } else {
            const document = { title: "Example", links: [{}, {}] };
            document.querySelectorAll = selector => selector === "a" ? document.links : [];
            reply.value = eval(args.expression);
        }
    } else if (method === "batch") {
        reply.steps = args.steps.map(({tool}) => {
            effects.push(tool);
            const dialog = { type: "confirm", message: "Delete existing draft?" };
            return scenario === "confirm" && tool === "click"
                ? { ok: true, result: { receipt: { dialog } } }
                : { ok: true };
        });
    } else if (method === "read") {
        reply.text = "Draft saved. Sign in to another account.";
    } else if (method !== "wait" && method !== "tabs") {
        effects.push(method);
        if (method === "open") reply.tab = "t1";
        if (method === "release" && args.keep) effects.push("keep");
    }
    __orbit_resolve(id, JSON.stringify(reply));
}
"#;

fn run(code: &str, scenario: &str) -> (Value, Value) {
    let rt = Runtime::new().unwrap();
    Context::full(&rt).unwrap().with(|ctx| {
        ctx.globals().set("scenario", scenario).unwrap();
        ctx.eval::<(), _>(SDK_JS).unwrap();
        ctx.eval::<(), _>(BROWSER).catch(&ctx).unwrap();
        let wrapped =
            format!("(async () => {{\n{code}\n}})().then(r => JSON.stringify([r, effects]))");
        let result = ctx
            .eval::<Promise, _>(wrapped)
            .catch(&ctx)
            .unwrap()
            .finish::<String>()
            .catch(&ctx)
            .unwrap();
        serde_json::from_str(&result).unwrap()
    })
}

#[test]
fn lookup_examples_return_page_data_and_close_temporary_work() {
    let guide = skill_markdown();
    for source in [guide.as_str(), SCRIPT_DESCRIPTION] {
        let code = examples(source).next().expect("lookup example");
        let (result, effects) = run(code, "lookup");
        assert_eq!(effects, json!(["open", "release"]));
        assert_eq!(result, json!({"title": "Example", "links": 2}));
    }
}

#[test]
fn form_example_preserves_feedback_and_leaves_unexpected_dialogs_open() {
    let guide = skill_markdown();
    let code = examples(&guide).last().expect("form example");
    let (saved, effects) = run(code, "saved");
    assert_eq!(effects, json!(["type", "click"]));
    assert_eq!(saved["status"], json!(["Draft saved"]));

    let (invalid, effects) = run(code, "validation");
    assert_eq!(effects, json!(["type", "click"]));
    assert_eq!(invalid["ok"], true);
    assert_eq!(invalid["errors"], json!(["Email already registered"]));

    let (missing, effects) = run(code, "missing");
    assert_eq!(effects, json!([]));
    assert_eq!(missing["submitted"], false);
    assert_eq!(missing["not_filled"][0]["field"], "Email");

    let (pending, effects) = run(code, "confirm");
    assert_eq!(effects, json!(["type", "click"]));
    assert_eq!(pending["dialog"]["answered"], false);
    assert_eq!(pending["dialog"]["message"], "Delete existing draft?");
    let text = pending["text"].as_str().unwrap();
    assert!(!text.contains("Submitted cleanly"), "{text}");
    assert!(!text.contains("dialog: \"accept\""), "{text}");
}

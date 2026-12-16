# Build tasks for Sedna (orbit-browser / gpui-cef).
#
# Two environment variables have to be set on every build:
#   CEF_PATH — where the CEF binaries live. cef-dll-sys downloads them (~500MB)
#              if they are missing. Set it yourself to use another CEF, such as
#              the codec build from docs/codecs.md.
#   CXXFLAGS — a workaround for installations where the Command Line Tools libc++
#              headers are broken. A stale
#              /Library/Developer/CommandLineTools/usr/include/c++/v1 shadows the
#              complete libc++ in the SDK, and libcef_dll_wrapper then fails to
#              build with "<atomic> not found". Reinstalling the Command Line
#              Tools makes this unnecessary.

set positional-arguments

sdk := if os() == "macos" { `xcrun --show-sdk-path 2>/dev/null || echo ""` } else { "" }

# The codec build from docs/codecs.md is used when it is there, so a rebuild
# does not quietly go back to a CEF without H.264.
cef_codecs_dir := home_directory() / ".local/share/cef-codecs"
default_cef := if path_exists(cef_codecs_dir) == "true" { cef_codecs_dir } else { home_directory() / ".local/share/cef" }
python := if os() == "windows" { "python" } else { "python3" }
export CEF_PATH := env_var_or_default("CEF_PATH", default_cef)
export CXXFLAGS := if sdk != "" { "-nostdinc++ -isystem " + sdk + "/usr/include/c++/v1" } else { env_var_or_default("CXXFLAGS", "") }

# Refuse commits on main in the primary checkout (see .agents/rules/git-worktrees.md)
hooks:
    git config core.hooksPath scripts/git-hooks

# New worktree on branch NAME from a freshly fetched origin/main
wt-new NAME:
    {{python}} scripts/worktrees.py new {{NAME}}

# Every worktree: behind/ahead of origin/main, uncommitted files, merged or not
wt-status:
    {{python}} scripts/worktrees.py status

# Remove clean worktrees that origin/main already has (dry run without --yes)
wt-prune *ARGS:
    {{python}} scripts/worktrees.py prune {{ARGS}}

# Check that the prerequisites are in place
[unix]
doctor:
    @if [ "$(uname -s)" = "Darwin" ]; then \
        echo "xcode-select: $(xcode-select -p)"; \
        xcrun -f metal >/dev/null 2>&1 \
          && echo "metal:       ok" \
          || echo "metal:       not found (only needed without gpui's runtime_shaders feature)"; \
        test -f "{{sdk}}/usr/include/c++/v1/atomic" \
          && echo "libc++:      ok ({{sdk}})" \
          || echo "libc++:      NOT FOUND in the SDK"; \
        command -v ninja >/dev/null && echo "ninja:       ok" || echo "ninja:       missing — brew install ninja"; \
        command -v cmake >/dev/null && echo "cmake:       ok" || echo "cmake:       missing — brew install cmake"; \
    else \
        command -v ninja >/dev/null && echo "ninja:       ok" || echo "ninja:       missing"; \
        command -v cmake >/dev/null && echo "cmake:       ok" || echo "cmake:       missing"; \
    fi

[windows]
doctor:
    @where ninja >nul 2>&1 && echo ninja:       ok || echo ninja:       missing
    @where cmake >nul 2>&1 && echo cmake:       ok || echo cmake:       missing

check:
    cargo check --workspace

build:
    cargo build -p orbit-browser

# Assemble the .app bundle. CEF finds its framework and helper processes through
# the bundle layout. GitHub Actions CI runs this automatically on PRs (optional
# locally when debugging macOS GUI/CEF/Agent changes).
bundle:
    cargo run -p xtask

# A local optimized preview with independent profile, app and helper IDs.
[macos]
preview:
    scripts/stock-cargo.sh run -p xtask -- preview

# Bundle and launch
[macos]
run: bundle
    open target/bundle/orbit-browser.app

[linux]
run: bundle
    ./target/bundle/orbit-browser/orbit-browser

[windows]
run: bundle
    target\bundle\orbit-browser\orbit-browser.exe

# Local macOS gate: run the app for real and drive it over CDP. Needs a bundle.
# (Not run in GitHub Actions CI, which runs check, unit tests, doc, and bundle build only.)
smoke *ARGS:
    {{python}} scripts/smoke_test.py "$@"

# Local macOS gate: lightweight Agent E2E & Space verification suite.
# (Not run in GitHub Actions CI.)
test-agent *ARGS:
    {{python}} scripts/agent_harness.py "$@"

# Local macOS gate: lightweight Space-style verification suite (isolated or --live).
# (Not run in GitHub Actions CI.)
verify *ARGS:
    {{python}} scripts/agent_harness.py "$@"

# Native GPUI review in an isolated browser. One JSON request per line.
[macos]
ui-review *ARGS:
    {{python}} scripts/ui_review.py "$@"

# Local macOS perf gate: real-window Space-switching benchmark under heavy tabs.
perf-space *ARGS:
    {{python}} scripts/perf_space.py "$@"

# Local macOS perf bench: agent latency, token cost and concurrency over `sedna mcp` (needs a bundle).
bench-agent *ARGS:
    {{python}} scripts/agent_bench.py "$@"

# Local macOS bench: open-ended tasks done by a real Claude Code agent with Sedna and with EgoLite;
# success, tokens, turns and time. Needs ANTHROPIC_API_KEY and a release bundle.
bench-agent-tasks *ARGS:
    {{python}} scripts/agent_task_bench.py "$@"

test:
    cargo test --workspace
    {{python}} -m unittest discover -s scripts -p 'test_*.py'

# Release recipes below run on stock Cargo (scripts/stock-cargo.sh), even when
# ~/.cargo/bin/cargo is a replacement such as huacnlee/cargo.

# Local macOS gate before any release or tag: on a clean tree, runs fmt,
# clippy, tests, bundle, smoke and a few agent checks, then marks HEAD as
# passed in target/preflight/. release, tag and publish refuse an unmarked HEAD.
preflight:
    scripts/stock-cargo.sh run -p xtask -- preflight

# A release-profile bundle in target/release-bundle, ad-hoc signed
release *ARGS:
    scripts/stock-cargo.sh run -p xtask -- release "$@"

# The same, built for the Keychain and signed with ORBIT_SIGN_IDENTITY
release-signed *ARGS:
    scripts/stock-cargo.sh run -p xtask -- release --signed "$@"

# Tag HEAD as vVERSION once it has passed preflight. Pushes nothing.
tag *ARGS:
    scripts/stock-cargo.sh run -p xtask -- tag "$@"

# Send the signed release to Apple and staple the ticket
notarize:
    scripts/stock-cargo.sh run -p xtask -- notarize

# The whole release into ORBIT_RELEASES_DIR, ending with what to upload
publish *ARGS:
    scripts/stock-cargo.sh run -p xtask -- publish "$@"

# Copy the release to /Applications
install:
    scripts/stock-cargo.sh run -p xtask -- install

fmt:
    cargo fmt

fmt-check:
    cargo fmt --check

clippy:
    cargo clippy --workspace --all-targets -- -D warnings

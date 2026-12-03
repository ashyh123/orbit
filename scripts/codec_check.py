#!/usr/bin/env python3
"""Verifies proprietary and standard media codecs on a bundled Orbit app over CDP.

Replaces the codec-* checks removed from scripts/smoke_test.py so
scripts/build-cef-codecs.sh and docs/codecs.md have a standalone verifier:

    python3 scripts/codec_check.py --bundle "target/release-bundle/Orbit Browser.app"
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sys
import tempfile

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import smoke_test as smoke  # noqa: E402

CODECS = [
    ("codec-h264", "H.264", 'video/mp4; codecs="avc1.42E01E"'),
    ("codec-aac", "AAC", 'audio/mp4; codecs="mp4a.40.2"'),
    ("codec-hevc", "HEVC", 'video/mp4; codecs="hvc1.1.6.L93.B0"'),
    ("codec-vp9", "VP9", 'video/webm; codecs="vp9"'),
    ("codec-av1", "AV1", 'video/webm; codecs="av01.0.05M.08"'),
    ("codec-opus", "Opus", 'audio/webm; codecs="opus"'),
    ("codec-mp3", "MP3", "audio/mpeg"),
]

PROPRIETARY_CHECKS = {
    "codec-h264",
    "codec-aac",
    "codec-hevc",
    "codec-h264-mse",
    "codec-h264-decode-frame",
}


def bundle_has_codecs(bundle):
    framework = bundle / "Contents/Frameworks/Chromium Embedded Framework.framework"
    return (framework / "Resources/orbit-cef-build.json").exists()


def expected_failures(has_codecs):
    if has_codecs:
        return {}
    return {name: "stock CEF, see docs/codecs.md" for name in PROPRIETARY_CHECKS}


def make_codec_check(check_id, label, content_type):
    def run(ctx):
        kind = "audio" if content_type.startswith("audio/") else "video"
        script = (
            f"document.createElement({json.dumps(kind)})"
            f".canPlayType({json.dumps(content_type)})"
        )
        answer = ctx.page().eval(script)
        if not answer:
            raise smoke.Failed(f"{content_type} is not playable")
        return f"{answer} ({content_type})"

    return (check_id, f"canPlayType: {label}", run)


def check_media_source(ctx):
    content_type = CODECS[0][2]
    script = f"MediaSource.isTypeSupported({json.dumps(content_type)})"
    if not ctx.page().eval(script):
        raise smoke.Failed("MediaSource says no, so most video sites will too")
    return "supported"


def check_h264_decode_frame(ctx):
    page = ctx.page()
    src = ctx.site.url("/float.mp4")
    page.eval(
        f"""(() => {{
          let v = document.getElementById('codec-h264-video');
          if (v) v.remove();
          v = document.createElement('video');
          v.id = 'codec-h264-video';
          v.muted = true;
          v.playsInline = true;
          v.preload = 'auto';
          v.src = {json.dumps(src)};
          document.body.appendChild(v);
          v.play().catch(() => {{}});
          return true;
        }})()"""
    )

    def decoded():
        state = page.peek(
            "(() => { const v = document.getElementById('codec-h264-video');"
            " return v ? {ready: v.readyState, width: v.videoWidth, height: v.videoHeight,"
            " error: v.error ? v.error.code : null} : null; })()"
        )
        if not state:
            return None
        if state["error"] is not None:
            raise smoke.Failed(f"video element error code {state['error']}")
        if state["ready"] >= 2 and state["width"] > 0:
            return state
        return None

    state = smoke.wait_until(decoded, 10, 0.2)
    if not state:
        raise smoke.Failed("video never reached readyState >= 2 with videoWidth > 0")
    return f"readyState={state['ready']} ({state['width']}x{state['height']})"


CHECKS = [make_codec_check(*codec) for codec in CODECS] + [
    ("codec-h264-mse", "MediaSource: H.264", check_media_source),
    ("codec-h264-decode-frame", "Decode H.264 frame (float.mp4)", check_h264_decode_frame),
]


def parse_arguments(argv):
    parser = argparse.ArgumentParser(
        description="Verify media codec support on an Orbit Browser bundle over CDP."
    )
    parser.add_argument(
        "--bundle",
        type=pathlib.Path,
        default=smoke.ROOT / "target/bundle/orbit-browser.app",
        help="the .app to test (default: the dev bundle)",
    )
    parser.add_argument(
        "--out",
        type=pathlib.Path,
        default=smoke.ROOT / "target/codec-check",
        help="where results and logs go (default: target/codec-check)",
    )
    parser.add_argument("--list", action="store_true", help="list the codec checks and stop")
    parser.add_argument("--startup-timeout", type=int, default=90)
    parser.add_argument("--attach", type=int, metavar="PORT")
    return parser.parse_args(argv)


def main(argv=None):
    arguments = parse_arguments(argv)
    if arguments.list:
        for check_id, label, _ in CHECKS:
            print(f"{check_id:22} {label}")
        return 0
    out = arguments.out
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="orbit-codec-") as scratch:
        scratch = pathlib.Path(scratch).resolve()
        with smoke.TestSite(scratch) as site:
            if arguments.attach:
                downloads = scratch / "Downloads"
                downloads.mkdir()
                ctx = smoke.Context(arguments.attach, site, downloads, attached=True)
                rows = smoke.run_all(ctx, CHECKS, expected_failures(has_codecs=False))
                smoke.report(rows, out)
                return smoke.exit_status(rows)

            bundle = arguments.bundle
            if not (bundle / "Contents/Info.plist").is_file():
                return smoke.startup_failure(f"{bundle} is not a bundle, build it first", out)
            if smoke.screen_is_locked():
                return smoke.startup_failure(
                    "the screen is locked, and a locked Mac draws no windows: unlock it first", out
                )
            print(f"Testing codecs on {bundle}", flush=True)
            app = smoke.App(bundle, scratch, out, smoke.free_port(), arguments.startup_timeout)
            try:
                reason = app.wait_for_page(arguments.startup_timeout)
                if reason:
                    app.collect_diagnostics()
                    return smoke.startup_failure(reason, out)
                ctx = smoke.Context(
                    app.port, site, app.downloads, app.process, log=out / "app.log", app=app
                )
                rows = smoke.run_all(ctx, CHECKS, expected_failures(bundle_has_codecs(bundle)))
                app.collect_diagnostics()
            finally:
                app.stop()
            status = smoke.exit_status(rows)
            if status:
                print(f"--- app.log\n{smoke.tail(out / 'app.log')}\n", flush=True)
            smoke.report(rows, out)
            return status


if __name__ == "__main__":
    sys.exit(main())

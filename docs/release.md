# Releasing Sedna

[Documentation index](README.md) · [Build and run](development.md#build-and-run) ·
[Local checks and CI](development.md#testing-and-typechecking)

These steps run on macOS. For a local optimized build with its own profile,
use the [preview](development.md#local-preview). To install the standard
bundle on this Mac, follow [the ad-hoc path](#the-ad-hoc-path).

Sedna ships with empty values in [updates.json](../xtask/updates.json) and
[telemetry.json](../xtask/telemetry.json). Publishing requires a Developer ID,
notary credentials, a [CEF build with codecs](codecs.md) and a configured
[Sparkle feed](#updates). Telemetry is optional. The upstream project tested
signing, notarization, disk images, the feed and a delta update with Orbit
Browser 0.1.0 and 0.1.1 in November 2026.

| Task | What it does |
|---|---|
| `cargo run -p xtask` | Dev profile into `target/bundle/orbit-browser.app`. Not sealed, the linker's ad-hoc signature only. |
| `xtask release` | Release profile into `target/release-bundle/Sedna.app`, ad-hoc signed. Runs on this Mac only. |
| `xtask release --signed` | The same, built for the real Keychain and signed with your Developer ID. The updater depends on [configuration and team](#official-keys). |
| `xtask sign [--ad-hoc] [APP]` | Signs a bundle that already exists, if it was built for that kind of signature. |
| `xtask notarize [APP]` | Sends it to Apple, staples the ticket, zips the result into `target/updates/`, and makes a signed, notarized and stapled disk image beside it. |
| `xtask publish [--skip-smoke] [--offline]` | The whole release, from a committed tree to files ready to upload. See [Publishing](#publishing). |
| `xtask install [APP]` | Verifies the standard bundle and its staged copy before replacing `/Applications/Sedna.app`. Quit Sedna first. |
| `xtask sparkle` | Fetches the pinned Sparkle and prints where its tools are. |

`xtask` here means `cargo run -p xtask --`, and the `justfile` has `preflight`,
`release`, `release-signed`, `tag`, `notarize`, `publish` and `install` recipes.
Use the recipes: they run on stock Cargo through `scripts/stock-cargo.sh`, even
where `~/.cargo/bin/cargo` is a replacement such as huacnlee/cargo, which moves
`deps/` out of `target/` and deletes it, breaking the `.dSYM` links.

The version comes from `[workspace.package]` in `Cargo.toml`. Bump it for every
release: Sparkle compares it.

`[profile.release]` in `Cargo.toml` uses thin LTO and writes a `.dSYM` next to
each binary in `target/release/`, which the next build overwrites. `xtask publish`
keeps a copy per version, see [Crash reports](#crash-reports).

## What you have to do once

These steps are for Developer ID signing and notarization. Local development,
preview and ad-hoc builds need no Apple Developer account.

1. Enroll at <https://developer.apple.com/programs/>. See [Passkeys](#passkeys)
   before choosing individual or organization.
2. Install Xcode and select it with `xcode-select`.
3. In Xcode, Settings, Accounts, Manage Certificates, add a **Developer ID
   Application** certificate. It has to be that kind, Apple Development will not
   notarize.
4. Find its name:

   ```sh
   security find-identity -v -p codesigning
   ```

5. Make an app-specific password at <https://account.apple.com>, and store it,
   with your Team ID from the membership page:

   ```sh
   xcrun notarytool store-credentials sedna-notary \
     --apple-id you@example.com --team-id ABCDE12345
   ```

6. Put these in your shell profile:

   ```sh
   export ORBIT_SIGN_IDENTITY="Developer ID Application: Your Name (ABCDE12345)"
   export ORBIT_NOTARY_PROFILE=sedna-notary
   ```

CI or another unattended machine can set `ORBIT_NOTARY_APPLE_ID`,
`ORBIT_NOTARY_TEAM_ID` and `ORBIT_NOTARY_PASSWORD` instead of the profile, but that
puts the password on a command line.

Each task stops with a message naming what is missing rather than producing an
unsigned file that looks signed.

## Publishing

Read [the Keychain section](#the-keychain) before the first signed build.
Complete [Developer ID setup](#what-you-have-to-do-once), configure
[Updates](#updates) and select the [codec build](codecs.md#using-it).
For each release, bump `version` in `[workspace.package]`, run `just check`
to refresh `Cargo.lock`, then commit the changes. Run the following on that
clean commit.

```sh
just preflight
just tag
just publish
```

### Preflight

CI builds the app without launching it. A startup panic shipped in 0.3.4
that way. Run `just preflight` on an unlocked Mac, with no other browser
test suite running. [The preflight code](../xtask/src/preflight.rs) checks
the tree is clean, runs formatting, Clippy, Rust tests, rustdoc with warnings
as errors and Python tests, then builds a dev bundle and runs smoke. It
selects `tools-and-core`, `quiet-space-handoff`, `isolation-guardrails` and
`cycle-leak-probe` from verify. For full coverage of the default suite,
including OSR screenshots, [run verify separately](development.md#testing-and-typechecking).

If all commands exit successfully, the tree is still clean and HEAD has
not moved, preflight writes `target/preflight/<commit>.ok`. Review the
smoke results in `target/preflight/<commit>/smoke/results.json` and the
agent report in `target/preflight/<commit>/verify` for any skipped checks.

`release`, `release --signed`, `tag` and `publish` refuse a HEAD without that
mark. A new commit, even one that only bumps the version, needs preflight again.
The mark records only the commit ID. `tag` and `publish` recheck the working
tree. Standalone `release` and `release --signed` can still build uncommitted
changes under an existing mark. Keep the checkout and CEF build unchanged
between checks and packaging. `--skip-preflight` bypasses the mark with a
warning. Reserve it for machines where the app cannot run and record why.

`just tag` makes an annotated `vX.Y.Z` tag for the workspace version on HEAD and
pushes nothing.

### What publish checks and produces

[`xtask publish`](../xtask/src/publish.rs) stops at the first failed step.

1. Checks the tree, version and setup before starting the long build.
   - The Git tree must be clean, including untracked files.
   - `vendor/zed` must match the revision pinned in `scripts/vendor-gpui.sh`
     with exactly the changes in `patches/gpui-*.patch`.
   - `cargo fetch --locked` checks the lockfile for the target Mac.
   - The version must be newer than the latest local release and every
     version offered on the live feed. `--offline` skips only the live feed
     comparison. By default a failed fetch stops the run.
   - The signing identity must be unique in the Keychain and match the
     configured update team. After renewal, use the SHA-1 hash shown by
     `security find-identity -v -p codesigning` to disambiguate certificates.
   - `notarytool history` checks the notary credentials. Sparkle's
     `generate_keys -p` must return the public key in `xtask/updates.json`.
2. Builds an ad-hoc `release` of the same commit and CEF and runs
   `scripts/smoke_test.py` on it. A signed build ignores the debugging port and
   dev hooks the test drives the app through, so the test cannot run on it.
   `--skip-smoke` leaves this out, for when it has just passed on the same commit.
3. Builds and signs `release --signed` with `--locked`. Check that one by hand.
   The run fails if any Mach-O file in the bundle
   needs a newer macOS (`minos`, as `vtool -show-build` reads it) than
   `MINIMUM_SYSTEM_VERSION` in `xtask/src/info_plist.rs` promises.
4. Notarizes and staples the app and zips it, for Sparkle.
5. Makes the disk image for people downloading by hand: the app and a link to
   /Applications, compressed, signed with the Developer ID, notarized and
   stapled.
6. Keeps the dSYMs and their UUIDs.
7. Runs Sparkle's `generate_appcast` over the releases folder's `updates/`,
   which signs the feed and makes delta updates from the older zips there, and
   embeds the release notes (`--embed-release-notes`, see below).
   [The feed check](../xtask/src/sparkle.rs) requires a nonempty
   `sparkle:edSignature` for this version's archive and each delta. It also
   checks that the feed has a signature and its declared byte count matches
   the preceding text. Sparkle handles cryptographic verification at update time.
8. Writes `release.json`, which marks the version as released, and prints what
   to upload where, the feed last. The record also names the Zed
   revision, the `cef` crate from `Cargo.lock`, and the CEF build's
   `orbit-cef-build.json` (null for stock CEF).

**Never edit `appcast.xml` by hand after `generate_appcast`.** The feed is signed
over its exact bytes, so any change, even whitespace, breaks the signature, and
every copy of the app refuses the feed, for 20 days by default. To change it, run
`generate_appcast` again (`xtask publish` does).

### Release notes

Write them in Markdown as `Sedna X.Y.Z.md` in the releases folder's
`updates/`, next to where the zip goes, before `xtask publish`. Step 1 says
whether it found them. `generate_appcast` embeds them in the version's item,
because publish passes `--embed-release-notes` (Sparkle 2.10.1's
`generate_appcast --help`: release note files for new items are embedded, and
`.md` ones are marked as Markdown). Embedded notes are covered by the feed's
signature, so there is no separate file to upload or sign. Without the file the
item has no notes.

`just publish` sends the app and disk image to Apple for notarization. You
still need to upload the release files to your own hosting provider in the
order it prints. A live feed with missing archives offers an update that fails.

### Where the files are served from

Not set up yet. `feed_url` in `xtask/updates.json` is the address every copy of
the app checks; pick one that will never change (a domain you own that
redirects, rather than a raw GitHub URL), because changing it later strands
every installed copy on the old feed.

One way that works: publish each version as a GitHub release of your own
repository and serve `appcast.xml` from a stable URL that redirects there.
GitHub writes a space in a file's name as a dot, so `Sedna X.Y.Z.zip` is
uploaded as `Sedna.X.Y.Z.zip`; the feed's archive URLs must match what your
redirects serve. Do not mark a release as a pre-release if a `/download` link
points at GitHub's `releases/latest`, which skips them.

Upload the archives and deltas first, check each through its public address
(`curl -sL <url> | shasum -a 256` against the file in the releases folder),
and publish `appcast.xml` last.

### The releases folder

Everything that has to outlive `cargo clean` goes here, by default
`~/Library/Application Support/Sedna Releases`. `ORBIT_RELEASES_DIR` points
it elsewhere, such as a synced or backed-up disk. It is refused inside
`target/`.

```text
updates/            generate_appcast's folder: every zip, the deltas, the feed
0.1.2/              the disk image, the zip as notarized, dSYMs/, uuids.txt,
                    release.json (commit and checksums)
```

Keep all of it. Delta updates are made from the older zips, the feed is
rewritten from them, and the dSYMs are the only way to read a crash report
from that release. A version folder without `release.json` is a run that
stopped part way; publishing the same version again overwrites it. If that run
got as far as the feed, the version check does not count it (and says so), and
the deltas to that version it made are removed first, because `generate_appcast`
would reuse them although they were made against another build.

## A signed release by hand

To try a Developer ID build before publishing, first check
[the Keychain migration steps](#the-keychain), [signing credentials](#what-you-have-to-do-once)
and [the CEF build](codecs.md#using-it). The manual steps leave the app in
`target/release-bundle/` and the notarized archives in `target/updates/`.
They do not archive dSYMs by version or generate a feed.

```sh
just preflight
just release
just smoke --bundle "target/release-bundle/Sedna.app"
just release-signed
just notarize
just install    # after quitting Sedna and backing up the profile
```

The smoke test runs on the ad-hoc build of the same source: it drives the app
through `ORBIT_DEBUG_PORT` and `ORBIT_DEV_*`, and a signed release ignores those,
along with Chromium switches on its command line (see `app/src/dev.rs`).
Otherwise anyone who can start the app could open a DevTools port into the
profile the Keychain unlocks for it.

`release --signed` stops if the bundle has stock CEF, which `CEF_PATH` falls
back to without a word. `--allow-stock-cef` lets it through, for a build that
will not go out.

Check the result by hand once. CEF's guide says to verify the installed app and
not just the build, because quarantine only applies to something downloaded:

```sh
codesign --verify --deep --strict --verbose=2 "/Applications/Sedna.app"
codesign --display --entitlements :- "/Applications/Sedna.app/Contents/Frameworks/orbit-browser Helper (Renderer).app"
spctl --assess --type execute --verbose=2 "/Applications/Sedna.app"
```

Then upload the disk image from `target/updates/` somewhere, download it with a
browser, open it from Finder, and drag the app to Applications. Do this at
least once for the first published release too.

## What signing does

`xtask sign` signs the bundle inside out. It signs the Mach-O files in each
framework, then the framework, each helper and finally the app. It uses
`--deep` only for verification so each process gets its own entitlements.
A release also moves CEF's flat framework to the versioned
layout, which Xcode 26 and later require and CEF's CMake macro does for its own
apps. The framework stays flat in a dev bundle.

Developer ID builds use the hardened runtime with the files in
[`xtask/entitlements/`](../xtask/entitlements/).

| Process | File | Grants |
|---|---|---|
| Main app | `app.entitlements` | Camera, microphone, location, Bluetooth, USB, print |
| Renderer helper | `renderer.entitlements` | `allow-jit`, for V8 |
| GPU helper | `gpu.entitlements` | `allow-jit` |
| Generic, Plugin and Alerts helpers | `helper.entitlements` | Nothing |

These are CEF's documented starting point (`docs/code_signing.md` in CEF), which
follows Chromium's own files. Chromium's list for the main app also has the photo
library, which Sedna has no use for.

`allow-unsigned-executable-memory` and `disable-library-validation` are left out
on purpose. CEF's guide says to add them only for a demonstrated need, and they
weaken the renderer more than anything else here. Everything in the bundle
carries your Team ID, so library validation should pass. If a signed build's
renderer or GPU process dies at startup, read the crash report, add the one
entitlement it needs to that process's file, and sign again. This is the first
thing to look at if a signed build will not show a page. The smoke test cannot
drive a signed bundle, so open one by hand and load a page. `GPUI_CEF_LOG` is
ignored there; macOS's crash report in Console names the process.

## The ad-hoc path

For a standard local install without an Apple Developer account, start
from a clean checkout and follow [preflight](#preflight). Keep ad-hoc
builds away from a profile used by a Developer ID build.

```sh
just preflight
just release    # target/release-bundle/Sedna.app
just install    # optional, replaces /Applications/Sedna.app
```

Quit Sedna before installation. The installer checks the standard bundle ID
and verifies both the source and the staged copy. It rejects the preview.
Ad-hoc builds use the mock Keychain and have no updater. macOS may ask for camera or
microphone permission again after a rebuild.

## The Keychain

CEF is told `--use-mock-keychain` unless `RuntimeOptions::use_keychain` is set.
With the mock, cookies on disk are encrypted with a fixed key. `main.rs` sets
`use_keychain` from `ORBIT_SIGNED_RELEASE`, which only `xtask release --signed`
passes to the compiler. Dev and ad-hoc builds never use the real Keychain, as an
unstable signature would prompt on every launch.

The secret is kept in an item of Sedna's own, "Sedna Safe Storage"
(`app/src/keychain.rs`, through CEF's `keychain_service_name` setting). Chromium's
default, "Chromium Safe Storage", is shared by every unbranded Chromium on the Mac,
and where another app had made it first, macOS would ask on first launch whether
it may read that app's item. Sedna never reads or copies the items of Orbit
Browser or of Chromium's default. Do not rename the item: the key stays behind under the old name and everyone is
signed out.

**Moving to the real Keychain makes existing cookies unreadable.** The first signed
launch creates a new secret, and everything encrypted under the old fixed key can
no longer be decrypted. You will be signed out everywhere. Site storage and
extension data are not encrypted with this key, but take the backup anyway,
wallets live there.

**Saved passwords are lost the same way.** With a CEF built with
[our patches](codecs.md#our-patches), Chromium's own password manager saves
sign-ins. In a dev or ad-hoc build those are encrypted with the mock Keychain's
fixed key, so they are not protected, and a signed build cannot read them. Use dev
builds with a throwaway profile and test sign-ins only, never real passwords. If a
profile that moves to the real Keychain has passwords worth keeping, export them
first on `chrome://password-manager/settings` and import the CSV again afterwards.

Before the first signed launch:

1. Make sure your password manager and 2FA recovery codes work without Sedna, since
   you are about to sign back in to everything.
2. Note what you only have a session for, such as sites you signed in to with a
   link in an email.
3. Quit Sedna and run `scripts/backup-profile.sh`. This is the way back.
4. Build, sign, notarize and install as above. Do not run the signed build until
   the backup has finished.
5. Launch `/Applications/Sedna.app`, sign in again, and quit and relaunch
   to check that the sessions stick.

To go back, quit Sedna, restore the backup, and run the old build.

**After the switch, keep dev builds off your profile.** They share
`~/Library/Application Support/Sedna` with the signed build and would read
it with the fixed key. Use the [local preview](development.md#local-preview)
or run the dev bundle with a throwaway home.

```sh
(
  scratch="$(mktemp -d)" || exit 1
  trap 'rm -rf "$scratch"' EXIT
  HOME="$scratch" target/bundle/orbit-browser.app/Contents/MacOS/orbit-browser
)
```

Do not try to keep the old sessions by putting the fixed key in the Keychain
yourself: that keeps the very key this change retires.

## Updates

Sparkle 2 does the updating, without any of its code being linked: `app/src/updates.rs`
loads the framework at runtime and drives `SPUStandardUpdaterController` through
`objc2`. The other option was a small checker of our own:

| | Sparkle 2 | Own checker |
|---|---|---|
| Signature checks | EdDSA on the archive, and on the feed itself | Would have to add an ed25519 dependency and write them |
| Swapping a running app | Its own installer tool, then a relaunch | Would have to be written, for a bundle of hundreds of MB with live helpers |
| Delta updates | `generate_appcast` makes them | No |
| UI | Its own AppKit windows | Would have to be written, and gpui cannot draw over a page |
| Cost | One framework to fetch and sign | All of the above, in security-sensitive code nobody else reviews |

Sparkle can be done properly here, so it won. It stays out of the build unless
`xtask/updates.json` is filled in and the release is signed by the team it names
(see [Official keys](#official-keys)). It is pinned in
`xtask/src/sparkle.rs` by version and SHA-256, and its XPC services are removed,
because they only serve sandboxed apps and Sedna is not one.

What keeps unsigned code out: `SUPublicEDKey` makes Sparkle refuse an archive your
key did not sign, `SUVerifyUpdateBeforeExtraction` checks that before anything is
unpacked, and `SURequireSignedFeed` extends it to the feed and release notes. On
top of that Sparkle checks the new app's Developer ID against the running one.

### Setting it up

Once:

1. Get the tools, and make the key. The private half goes in your login Keychain,
   and the public half is printed:

   ```sh
   SPARKLE="$(cargo run -q -p xtask -- sparkle)"
   "$SPARKLE/generate_keys"
   ```

2. Export the private key and store it somewhere safe. Losing it is close to
   final: Sparkle then only takes a new key from a Developer ID signed disk
   image, see below:

   ```sh
   "$SPARKLE/generate_keys" -x sedna-sparkle-private-key
   ```

3. Pick an https URL for the feed, and fill in `xtask/updates.json`:

   ```json
   {
     "feed_url": "https://updates.example.com/orbit/appcast.xml",
     "public_key": "the base64 string from generate_keys",
     "team_id": "your Team ID, the ABCDE12345 in your signing identity"
   }
   ```

   None of the values is secret, commit them. With the first two empty the updater is off:
   xtask says so at build time, the app logs it, and Check for Updates in the menu
   explains. A half-filled file or an http feed stops the build.

`xtask publish` then runs `generate_appcast` for each release, with
`--download-url-prefix` set to the folder the feed URL is in, so the zip and its
deltas go next to the feed. The EdDSA private key is read from the login
Keychain, where `generate_keys` put it. To run it by hand:

```sh
"$SPARKLE/generate_appcast" "$ORBIT_RELEASES_DIR/updates"
```

A build from before the updater, or an ad-hoc one, cannot update itself: install
the first updating release by hand.

By default Sparkle gives up on feed signing after 20 days of failures, and
`SUSignedFeedFailureExpirationInterval` changes the period. That alone does not
rescue a lost key: with `SUVerifyUpdateBeforeExtraction` set, Sparkle only takes a
new key from a Developer ID signed disk image. `xtask publish` makes one for every
release. To rotate, put the new public key in `xtask/updates.json`, publish, and
offer the disk image, not the zip, as that release's update. Unproven: check
Sparkle's documentation on key rotation before relying on it.

## Official keys

`xtask/telemetry.json` holds the optional PostHog project configuration for
usage counts and crash reports. `xtask/updates.json` holds the Sparkle feed
and EdDSA public key. Each configuration has its own `team_id`. Both are
empty in this checkout.

For each configured feature, xtask checks that the Developer ID signing
team matches. It reads the team from the parentheses at the end of
`ORBIT_SIGN_IDENTITY`. Given a SHA-1 hash, it looks up the identity with
`security find-identity -v -p codesigning`. An unreadable or mismatched signing team
leaves that feature out of standalone builds. Publishing requires the
update team to match. Forks should use their own feed, keys and team ID.

## Third-party notices

Every bundle gets `Contents/Resources/THIRD_PARTY_NOTICES.txt`, which
`xtask/src/notices.rs` writes from `cargo metadata` for the Mac it builds on: each
crate `orbit-browser` is built from (normal dependencies, not our workspace
crates), with its version, license and the license files from its package, each
distinct text once; then Sparkle's LICENSE when Sparkle is in the bundle, Tabler
Icons, the Unicode data the emoji names come from, FFmpeg (with the CEF commit
and patches from the framework's `orbit-cef-build.json`) and gpui-cef's origin.
CEF's `CREDITS.html`, from beside the framework it was built with, goes next to
it; a signed release fails without it. The About page opens both.

## Crash reports

`scripts/symbolize-crash.sh <report.ips>` reads the UUID of the crashed binary
from the report and looks it up in every `uuids.txt` in the releases folder, so
a report from any published release gets function names without picking the
build by hand. `xtask publish` refuses a dSYM whose UUIDs differ from the binary
in the bundle. Upstream releases 0.1.0 and 0.1.1 kept their dSYMs this way.

## Bumping CEF

Chrome ships security fixes about weekly and the cef crate follows, so do this
often. `.github/workflows/cef-watch.yml` runs `scripts/cef_watch.py` daily: when
CEF's stable builds for Apple Silicon, the cef crate or Chrome's Mac stable is
newer than what `Cargo.lock` and `scripts/build-cef-codecs.sh` pin, it opens an
issue labelled `cef-update`, or updates and comments on the open one. A source
that is down is noted and skipped. `python3 scripts/cef_watch.py --dry-run`
prints the same report locally.

Back up first: an engine upgrade can damage a profile.

1. Quit Sedna and run `scripts/backup-profile.sh`.
2. Update the crate: `cargo update -p cef -p cef-dll-sys` within a major, or
   change `cef = "158"` in `Cargo.toml` for a new one.
3. Make it build. `crates/gpui-cef/src/platform/cef/` is where the API changes
   land, and a new major can change the handlers' signatures. Typecheck, then
   `cargo test --workspace`.
4. Review the resolved `cef` version in `Cargo.lock`. Both
   [CI](../.github/workflows/ci.yml) and [nightly](../.github/workflows/nightly.yml)
   derive the CEF cache key from it automatically.
5. For a new major, compare `xtask/entitlements/` with Chromium's files at that
   revision, and `MINIMUM_SYSTEM_VERSION` in `xtask/src/info_plist.rs` with the
   branch's row in CEF's `branches_and_building.md`. Compare the macOS section of
   CEF's `code_signing.md` too.
6. Rebuild CEF with codecs, see [codecs.md](codecs.md). The script's three pins
   have to change first, and the Cargo.lock check stops it until they do.
7. Commit the bump, including `Cargo.lock` and the updated pins. Run
   [preflight](#preflight), then test the optimized ad-hoc bundle.

   ```sh
   export CEF_PATH="$HOME/.local/share/cef-codecs"
   just preflight
   just release
   p="target/release-bundle/Sedna.app"
   just smoke --bundle "$p"
   just verify --bundle "$p"
   python3 scripts/codec_check.py --bundle "$p"
   ```

   Investigate new failures against the previous bundle before releasing.
8. Try a copy of the profile with the appropriate Keychain build. Follow
   [Publishing](#publishing) for the version bump and preflight the final commit.

Sparkle is bumped the same way: change `VERSION` and `SHA256` in
`xtask/src/sparkle.rs`, and take the checksum from the release's page on GitHub.

## Passkeys

Touch ID and iCloud passkeys need the entitlement
`com.apple.developer.web-browser.public-key-credential`, which is what lets an app
make passkey requests for any site.

- Only the **Account Holder of an organization's** Apple Developer account can
  request it, through <https://developer.apple.com/contact/request/macos-browsers-passkeys/>.
  An individual membership looks like it does not qualify, so check this before
  enrolling.
- Apple reviews each app. The criteria: the app declares the http and https
  schemes in its Info.plist, which it now does, offers a URL field, search or
  bookmarks at launch, and navigates straight to what it is given.
- Apple adds it as a managed capability, so the bundle then also needs a
  Developer ID provisioning profile for this identifier. A signature claiming
  the entitlement without the profile will not launch, so `app.entitlements`
  never has it.

Once Apple has granted it, make a Developer ID provisioning profile for
`io.github.ashyh123.sedna` (`IDENTIFIER` in `xtask/src/main.rs`) with the capability in the developer portal, download it,
and point `ORBIT_PROVISIONING_PROFILE` at it for `xtask release --signed`,
`xtask sign` or `xtask publish`. xtask then decodes it with `security cms -D`
and refuses it unless it is a macOS Developer ID profile, unexpired, for this
bundle identifier, from the signing identity's team, and grants the passkey
entitlement. It embeds it at `Contents/embedded.provisionprofile` and signs the
main app, only, with `app.entitlements` plus three keys whose values come from
the profile: `com.apple.application-identifier` (`TEAMID.io.github.ashyh123.sedna`),
`com.apple.developer.team-identifier`, and
`com.apple.developer.web-browser.public-key-credential`. Without the variable
nothing changes. `NSWebBrowserPublicKeyCredentialUsageDescription` is already
in the Info.plist.

The provisioning path and Alloy page behavior still need verification on
a Mac with the capability. The browser smoke suite has no passkey check.
See [the WebAuthn investigation](passkeys.md) for the Chromium and CEF
integration work and the paths that need testing.

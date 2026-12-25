# Kuldur handoff

Current as of 2026-12-13. M1, M1.5, M2 and the M3 browser are committed
(`17bef5b`). The workbench redesign below is in the working tree.

## What exists

- `src/config.rs`: YAML configuration plus environment overrides.
- `src/permissions.rs`: folder/area permissions, audit log, turn state and tamper restore.
- `src/access.rs`: one-click access levels (own folder, usual folders, full computer), the private places that stay closed, and which folder to offer when a path is refused.
- `src/work.rs`: long jobs. Reads "keep working", "I'll check in an hour" and "updates every 30 minutes" from the message, keeps the time and keeps the computer awake. The loop in `agent.rs` ends such a job only on "Finished:" or "Stuck:", four replies in a row without a tool, a decline, Stop, or 12 hours.
- `src/sandbox.rs`: path and command policy plus confirmation precedence.
- `src/tools/`: files, search, terminal, background processes, project check, schemas, audited dispatcher, settings-tool refusal.
- `src/browser.rs`: Chrome/Edge driven over DevTools: address policy, launch, permission gate. Below it: `tabs.rs` (tabs, pop-ups, frames, the check of every document address), `page.rs` (loading and reading), `act.rs` (click, type, choose, press, scroll), `search.rs` (engines, reading results side by side), `video.rs`.
- `src/scripts/kit.js`: the page script, in an isolated world of every frame: main text, numbered elements, waiting, what changed, cookie banners, bot-check detection.
- `src/tools/browser.rs`: the five browser tools the model sees (search, open, act, look, video).
- `src/model.rs`: Ollama and llama.cpp (`llama-server`) streaming clients.
- `src/agent.rs`: discussion/action routing, context trimming and guarded loop.
- `src/server.rs`, `src/server/api.rs`: WebSocket turns and the owner-only HTTP API.
- `src/store.rs`: projects and saved chats as JSON under `data/`.
- `src/system.rs`: RAM, VRAM, disk and loaded-model readings.
- `src/voice.rs`: dictation through a local `whisper-cli`.
- `src/watch.rs`, `src/watch/`: Live, the owner's real-time seeing and hearing. `watch.rs` holds the session and its start rules, `cut.rs` cuts sound at pauses, `listen.rs` the waiting list, captions and hands-free, `sound.rs` Windows recording, `see.rs` watching a window or screen, `timeline.rs` the memory. `src/server/watch.rs` is `/ws/live`. (`src/live.rs` is something else: the live browser view.)
- `src/documents.rs`, `src/media.rs`, `src/tools/reading.rs`: `read_document`, `look_at_image` and `watch_media` (needs ffmpeg). File text is untrusted and taints the turn.
- `src/desktop.rs`, `src/desktop/`, `src/tools/desktop.rs`: `desktop_look` and `desktop_act`. `desktop.rs` holds the rules, `windows.rs` and `macos.rs` the screen and input, `macos_rules.rs` the macOS lists and mappings; Linux answers "not available yet". Live checks on a test window: `cargo test --lib real_window -- --ignored --nocapture --test-threads=1` (moves the mouse for about a minute).
- `src/server/upload.rs`: chat attachments, stored in `workspace/attachments/<chat id>/`.
- `src/updater.rs`: GitHub Release checks, SHA-256 verification and self-restart.
- `frontend/`: dependency-free workbench (sidebar, chat, activity panel, settings).

Saved chats keep both the visible transcript and the model history, so reopening a
chat keeps its context. Project instructions are added to the system prompt. One
model turn runs at a time across all windows. `data/`, `tools/` and `frontend/` are
protected from the agent.

## Model backend

Default is Ollama. To use a `llama-server` (for example the Mac mini):

```powershell
$env:KULDUR_BACKEND = "llamacpp"
$env:OLLAMA_HOST = "http://<mac-address>:8080"
$env:KULDUR_MODEL_API_KEY = "<the --api-key value>"
```

`ollama.backend` and `ollama.host` in `config/config.yaml` work too; the key is read
from the environment only.

## Dictation

Put `whisper-cli.exe` (with its DLLs) and `ggml-base.bin` in `tools/whisper/`, or
point `KULDUR_WHISPER_CLI` and `KULDUR_WHISPER_MODEL` at them. The browser records,
converts to 16 kHz WAV and posts it to Kuldur; the text lands in the message box.
The temporary WAV is deleted after transcription.

## Live

The Live tab starts it. Live uses the same whisper program and model as dictation, but
keeps one `whisper-cli -f -` waiting with the model loaded and hands it the sound
through a pipe: no file and no loading time per sentence. Read from a pipe, whisper
prints text only in a named format, so it is asked for JSON.

The computer's sound is taken before the volume control, so captions work with the
volume at zero. While the computer plays something audible, microphone speech is
captioned but not sent as a message, because it may be the loudspeaker.

What was seen and heard goes with a message (up to 700 tokens, after everything else in
the request) and taints that turn. It is never part of the saved history.

Measured on the owner's laptop on 2026-12-23 (base model, debug build, generated clip):
captions 0.8 to 1.5 seconds after a sentence ends, including the half-second pause that
ends it; about 4% of the whole processor while someone speaks and about 1.5% in silence;
about 250 MB for the waiting whisper and 50 MB for Kuldur. Watching a window costs about
45 ms per second when nothing changes and 0.8 to 1.6 seconds of reading after a change.

Live checks (Windows). The first plays your own clip and prints only the expected words:

```powershell
$env:KULDUR_LIVE_CLIP = "clip.wav"; $env:KULDUR_LIVE_WORDS = "giraffe;umbrella"
cargo test --lib live_sound -- --ignored --nocapture
$env:KULDUR_LIVE_WINDOW = "title of your own test window"
cargo test --lib live_window -- --ignored --nocapture
```

## Verify

```powershell
cargo test -- --test-threads=1
cargo clippy --all-targets --all-features -- -D warnings
$env:CARGO_BUILD_JOBS = "1" # the Windows dependency graph can exhaust 16 GB in parallel
cargo build --release
```

## Publishing

1. Change the package version in `Cargo.toml` and update `Cargo.lock`.
2. Push `main`. If that version has no GitHub Release, `.github/workflows/release.yml`
   builds four native targets and publishes installers, portable archives and checksums.
3. `.github/workflows/pages.yml` publishes `site/`; its table loads all non-prerelease
   versions from GitHub Releases.

The updater repository is embedded by CI from `github.repository`. A local build needs
`KULDUR_UPDATE_REPOSITORY=owner/repository` at runtime to check the same channel.

## Not verified yet

- A complete answer from the real 30B model in the new workbench. The live model's
  interrupt path was verified in the browser on 2026-12-13.
- The llama.cpp client against a real `llama-server`.
- Dictation from a real microphone. `whisper-cli` and `ggml-base.bin` are installed and
  were tested with generated speech.
- Live with a real microphone, with a live chat model, and with a live vision model.
- The browser tools with the live model. They are tested against fixture pages and a few real sites, not driven by a model.
- Desktop control with a live chat or vision model, with several monitors or mixed
  scaling.
- Desktop control on macOS. `macos.rs` was type-checked on Windows against the real
  `objc2` crates, but never linked or run on a Mac. Test list: `docs/MAC_SETUP.md`.
- Kuldur.app now starts `kuldur` directly instead of through a script, so that macOS ties
  the permissions to the app. Not tried on a Mac yet.
- The coding tools with a live model (tested through `dispatch` only), and their
  Unix process handling (written, not compiled or run on this laptop).

## Safety rules that must not regress

1. Resolve symlinks/junctions before folder and protected-path checks.
2. Never let the model modify settings, source, manifests, logs, data or Git hooks.
3. Hard deny shell deletion and destructive disk commands.
4. Apply decline block before auto-approve.
5. Require a human after untrusted content even when auto-approve is enabled. During a
   long job the owner may answer once for all further file writes of that job
   (`trust_writes`); commands, deletions and the desktop still ask every time.
6. Audit every attempted tool call without file contents, typed text or screen contents.
7. Fail closed when no confirmation channel exists.
8. Every document the browser loads (redirects, scripts, frames, new tabs) passes `check_url` before the request leaves (`tabs::check_document`).
9. Kuldur never answers a bot check and never types into password or payment fields; both are the owner's.
10. Desktop control stays off until the owner turns it on; only a person approves a
    program, and refused windows and password fields stay refused.
11. Live is off at every start, only the owner's interface starts it, and it ends with its
    window. No sound, picture or timeline reaches the disk or the audit log. Notes from it
    taint the turn, speech never answers an approval, and windows that desktop control
    refuses are skipped or blacked out. Pictures are checked against
    `all_windows`, because blocked pop-ups may have no title.

12. Private places (`access::PRIVATE`) stay closed below any wider folder rule, and a folder
    that holds the home folder, a private place or Kuldur is never deleted or moved.
13. Only a long job outlives its page. Its open questions wait for the owner; silence is
    never a yes. Every job has its own broker, so no approval carries over.

The repository is public: https://github.com/ER404NF/Kuldur. A push to `main` with a new
version in `Cargo.toml` publishes a release.

## Next

M4 (Brain), M5 (skills), M6 (packaging). See `ROADMAP.md` and `docs/MAC_SETUP.md`.

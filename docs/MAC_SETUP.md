# Kuldur on a Mac

## Desktop control: what to switch on

macOS gives a program the screen, mouse and keyboard only when you switch that on
yourself. Kuldur cannot do it and never asks; Settings > Permissions in Kuldur says what
is missing.

1. Open System Settings > Privacy & Security > Accessibility, press +, choose Kuldur in
   Applications and switch it on.
2. Do the same under Screen & System Audio Recording (called Screen Recording before
   macOS 15).
3. Quit Kuldur and open it again from Applications.
4. In Kuldur, set Desktop to Ask in Settings > Permissions.

- **After an update** these permissions stop working, although the switches still look
  on. Kuldur has no paid Apple signature, so macOS takes each version for a new program.
  Remove Kuldur from both lists with -, add it again, then quit and open Kuldur.
- **Coming from 0.3.0 or older**, install the new .pkg once. The updater inside Kuldur
  replaces only the program, not the part of the app that starts it.
- **Started from a terminal** (`cargo run`), macOS asks for the permissions of the
  terminal, not of Kuldur. Do not leave them on there.
- macOS 15 and later ask now and then whether Kuldur may keep recording the screen.

### Test list for the first try

Use TextEdit with an empty document and nothing private open.

1. With Desktop on Ask but without the two permissions: the settings page and Kuldur's
   answer both name what is missing.
2. Ask "which programs are open?": the list matches, Terminal and System Settings say
   "off limits", and Kuldur's own window is refused.
3. Ask it to read the TextEdit window, type `Grüße, 你好 😀`, press ctrl+a, then ctrl+z.
   Shortcuts must act as Command. Try z and y on your own keyboard layout.
4. Click, double click, right click, scroll and drag in TextEdit or Calculator. On a
   Retina screen and on a second monitor the clicks must land where they should.
5. Move the mouse while it types: it must stop. Press Stop while it types: same.
6. Open a window with a password field: Kuldur must refuse to use it. Put the cursor
   into a password field of another program: Kuldur must not type anywhere.
7. Ask what is on the screen with a password manager and Terminal open: both must be
   black, as must the wallpaper, menu bar and Dock, but not the other windows.
8. Ask it to open Calculator, then Terminal (refused). Minimize TextEdit and ask Kuldur
   to use it.
9. Try a program built on web technology, such as Slack or Spotify.

For developers, with the permissions given to the terminal for this test only:

```text
cargo test --lib real_mac_screen -- --ignored --nocapture
```

# Running the model on the Mac mini (planned, not yet tried)

Decided 2026-12-13: host the model on the Mac mini M4 (16 GB) so the laptop stays
usable. Kuldur itself stays on the laptop. The Mac will also run the Fury server and
a proxy.

## Test first

Keep at least 25 GB of disk free. In the Mac's Terminal (needs Homebrew):

```text
brew install llama.cpp
```

```text
llama-server -hf mradermacher/Huihui-Qwen3-Coder-30B-A3B-Instruct-abliterated-i1-GGUF:Q4_K_M -ngl 0 -t 4 -c 8192 -np 1 --cache-ram 0 --jinja --host 127.0.0.1 --port 8080
```

The first run downloads about 18.7 GB. Open `http://127.0.0.1:8080`, ask for a small
function, then ask a second question. Note the tokens per second for both. Press
Ctrl+C if the Mac freezes or gets very sluggish.

Expected speed is 2-6 tokens/s. That is an estimate; nothing has been measured.

## After the test

1. Point Kuldur at it: see "Model backend" in `docs/HANDOFF.md`. The llama.cpp client
   exists but has not been run against a real `llama-server`.
2. Serve on the home network with `--host 0.0.0.0 --api-key <long random key>`.
3. Re-run the coding and tool-call checks from `docs/BENCHMARKS.md`.
4. Start the Fury server and proxy, then measure again with both running.

## Where Kuldur.app keeps your data

Chats, settings, permissions and the workspace are in `~/KuldurData`. Up to 0.3.0 they
were inside Kuldur.app, where installing a new version deleted them. From 0.4.0 the
installer copies them out first (`packaging/macos/preinstall`), and the first start copies
whatever is still in the app (`src/mac_data.rs`). `packaging/macos/check.sh` checks this on
GitHub for a new install, a reinstall and an update from inside the app.

## The Mac window

From 0.4.1 `src/mac_window.rs` shows the workbench in the system web view (WebKit), so no
browser is needed for it. Closing the window hides it and jobs go on; Quit ends Kuldur and
asks first while a job runs. It shows only its own address; other links open in the default
browser. The microphone needs the text in `packaging/macos/Info.plist`, which an update from
inside the app does not replace, so after 0.4.0 or earlier dictation needs the installer.

The model cannot know the user name and guesses `/Users/user/Desktop`, which macOS refuses
with error 13. The prompt names the real folders and `access::at_home` corrects the guess for
file tools before any check. Commands are refused with the right path instead.

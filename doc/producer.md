# Producer page

The producer page (`js/studio`) is a browser client for the
[Control API](api.md). Build it with Bun and serve it from `moq-studio` via
`--web-dir`, or host it separately with `--cors-origin`:

```sh
bun install --frozen-lockfile
bun run --cwd js/studio build
cargo run --locked -p moq-studio -- --scene show.toml --web-dir js/studio/dist
```

For local UI development with live reload, run `just join` (Vite dev server)
and connect to a running mixer allowed by `--cors-origin`.

## Connecting

- On a **loopback** listener (`127.0.0.1`), `moq-studio` prints a ready URL
  such as `http://127.0.0.1:8080/#token=TOKEN`. Pasting a new URL into the
  same tab reconnects it, including after a mixer restart.
- On a **non-loopback** listener or a separately hosted page, enter the mixer
  address and token in the connect form, or open the page with a URL fragment:
  `https://studio.example/#mixer=https%3A%2F%2Fmixer.example%3A8080&token=TOKEN`.
- Keep the link private. The browser leaves the fragment out of HTTP
  requests. The page strips it from the address bar immediately and stores the
  connection in `sessionStorage` until the tab closes.
- Enter the exact [API token](api.md#authentication-and-limits) in the form.
  When making a link, percent-encode each fragment value (for example,
  `a+b&c` becomes `a%2Bb%26c`).

Interactive drags, sliders, and other edits use the open authenticated
WebSocket command channel when it is available. The client falls back to the
same HTTP routes used by scripts when the socket is unavailable. Structured
server errors are shown using their safe `error.message` text.

## Stage, scenes, and layers

- **Stage manipulation**: Drag a layer to move it; drag a handle to resize it
  (hold `Shift` to stretch freely, hold `Ctrl`/`Command` to disable snapping).
  Hold `Alt` or toggle the stage **Crop** button to crop with the handles.
- **Preview & monitoring**: The stage plays the private MoQ feed when
  the same-origin `/api/v1/moq` preview is available. The browser fetches a
  short-lived ticket, presents it in MoQ SETUP credentials, and switches
  between `program` and `off-air` without dropping the connection or showing
  JPEGs in between. It falls back to authenticated JPEG frames before the first
  decoded frame, when playback fails or has no picture for two seconds, or when WebCodecs is unavailable. The **Listen** button monitors program audio when
  MoQ preview or host return audio is active. If the off-air audio encoder
  fails, the mixer republishes its track so listeners can subscribe again.
- **Scenes**: Click a scene card to **Take** it with the configured transition,
  or use **Cut** for an immediate switch. The pencil icon opens a scene
  **Off air** so edits stay private until **Take**, **Cut**, or **Back to
  program** is clicked.
- **Layers & audio**: **Always on top** layers draw over every scene. Audible
  sources show a Hear/Silence toggle, peak meter, and gain slider right beside
  their layer (unplaced audible sources appear under **Other sound**).
- **Inspector**: Edits the selected layer's source settings (text, color,
  media play/stop/loop/restart, paths, nested scene), position (Fit/Fill/Center),
  opacity, corner radius, border, drop shadow, crop, and sound (gain, pan,
  delay).
- **Compound edits**: Creating and placing a source uses one shared gesture, so
  undo removes both operations together. Source dimensions arrive through
  telemetry, which keeps portrait and other non-16:9 media at their natural
  aspect ratio. Duplicating a scene is one atomic operation and one undo step.

## Guests, outputs, and settings

- **Guests**: Invite guests by link or QR code, view live greenroom tiles, add
  their camera or screen to a scene, or revoke them. **Join as host** publishes
  your own camera, microphone, and screen into the room (requires `--relay` and
  `--room`).
- **Top bar**: **Go Live** / **End Stream**, **REC**, **Destinations** (add,
  toggle, configure quality/codec, remove), **Show settings** (canvas size and
  frame rate, editable with preview attached while off air), **Health**
  (`frame_time_us`, `encoder_load`, `gpu_copies`, source errors, recording
  files), and **Panic** (mutes broadcast sources, hides always-on-top layers,
  and cuts program to blank).

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| `1` to `9` | Take the matching scene |
| `Ctrl+Z` / `Command+Z` | Undo |
| `Ctrl+Shift+Z`, `Ctrl+Y` / `Command+Shift+Z`, `Command+Y` | Redo |
| Arrows / `Shift` + arrows | Nudge selected layer by 1 px / 10 px |
| `Ctrl+D` / `Command+D` | Duplicate selected layer |
| `Delete` / `Backspace` | Remove selected layer, unless it is locked |
| `Esc` | Deselect layer (or close open popover) |
| `Ctrl+Enter` / `Command+Enter` | Commit text in the Text inspector |

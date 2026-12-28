# Producer page

The producer page is a browser client for the control API. Build it with Bun,
then either serve it from the mixer or host it on another origin allowed by
`--cors-origin`.

```sh
bun install --frozen-lockfile
bun run --cwd js/studio build
moq-studio --scene show.toml --web-dir js/studio/dist
```

When the mixer serves the page, open the ready URL printed at startup. A page
hosted elsewhere asks for the mixer address and token. It can also be opened
with a fragment such as
`https://studio.example/#mixer=https%3A%2F%2Fmixer.example%3A8080&token=TOKEN`.
The page removes the token from the address bar and remembers it until the tab
closes.

## Stage and scenes

- Drag a layer to move it. Drag a handle to resize it. Hold Shift while resizing
  to stretch instead of preserving the current shape. Hold Alt to crop, and
  hold Ctrl or Command to disable snapping.
- Click a scene to take it with the configured transition, or use Cut for an
  immediate switch. The pencil opens a scene off air, where edits are private
  until it is taken.
- Layers under **Always on top** stay above every scene. A source with audio is
  heard automatically when it first enters program. Use the layer audio control
  or `muted` state when it should stay silent.
- The preview uses the private MoQ feed when `--preview-relay` and
  `--preview-token` are configured. It falls back to authenticated JPEG frames
  while a scene is off air or the private feed is unavailable.

## Guests and outputs

The Guests panel shows invited users and the greenroom. Invite by link or QR
code, then place a camera or screen source into a scene. **Join as host** puts
the producer's own camera, microphone, or screen in the room. Both features
need `--room`.

**Go Live**, **REC**, and **Destinations** control streaming and recording.
**Panic** mutes broadcast sources, hides always-on-top layers, and cuts to a
blank program.

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| `1` to `9` | Take the matching scene |
| `Ctrl+Z`, `Ctrl+Shift+Z`, `Ctrl+Y` | Undo or redo |
| Arrows, `Shift` + arrows | Nudge the selected layer by 1 or 10 pixels |
| `Ctrl+D` or `Command+D` | Duplicate the selected layer |
| `Delete` or `Backspace` | Remove the selected layer |
| `Esc` | Deselect the layer |

The page uses only the control API, so scripts can perform the same edits. See
[Control API](api.md) for route and WebSocket details.

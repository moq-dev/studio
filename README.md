# kixel.live Studio

`moq-studio` is a native streaming studio for Linux, macOS, and Windows. It
composes cameras, screens, windows, images, colors, text, web pages,
and broadcasts from a relay into scenes on the GPU, mixes their audio, and publishes the result to a
[MoQ](https://github.com/moq-dev/moq) relay, and to any number of
[RTMP and WHIP servers](#more-destinations) beside it. It is early.

Each [release](https://github.com/moq-dev/studio/releases) includes
`SHA256SUMS` with the SHA-256 digest of each package. To verify that a download
came from Studio's Release workflow on `main`, use the GitHub CLI with the
filename of your Flatpak, disk image, installer, or `SHA256SUMS` itself.

```bash
gh attestation verify moq-studio-x86_64.flatpak --repo moq-dev/studio --signer-workflow moq-dev/studio/.github/workflows/release.yml --source-ref refs/heads/main
```

On Linux, each release ships a Flatpak bundle for x86_64 and aarch64:

```bash
flatpak install --user moq-studio-x86_64.flatpak
flatpak run live.kixel.studio
```

Its menu entry opens [your shows](#your-shows) and saves every show's
recordings to your Videos folder, which Settings, Recording then cannot change.
The sandbox reaches
cameras through the camera portal, which asks once, and files under your home
directory. The virtual camera is its PipeWire node only, since the sandbox
has no `/dev/video*`.

On macOS, Studio runs on Apple silicon only and requires macOS 13 or later.
Each release ships the signed and notarized `moq-studio-macos-arm64.dmg`.
Open the disk image and drag **kixel.live Studio** to Applications.
Opened from Finder or the Dock, it opens
[your shows](#your-shows). macOS asks you to grant it the camera, microphone, and Screen &
System Audio Recording permissions, the last in System Settings > Privacy &
Security, and only once you ask for a screen, a window, or system audio; quit
and reopen the studio after allowing that one. Run it from a terminal with the flags below as
`"/Applications/kixel.live Studio.app/Contents/MacOS/moq-studio"`.

On Windows, Studio needs 64-bit Windows 10 version 1903 or later. Each release
ships the installer `moq-studio-windows-x86_64.exe`, which installs for you
alone, without an administrator, in `%LOCALAPPDATA%\Programs\moq-studio` unless
you choose another folder, and adds **kixel.live Studio** to the Start menu, which opens
[your shows](#your-shows). It is not signed, so SmartScreen may stop it: check
the download as above, then choose **More info**, **Run anyway**. Run a newer
installer to upgrade. Close Studio first, since neither the installer nor the
uninstaller runs while it is open. Uninstalling from Settings, Apps leaves
your recordings, your shows and settings in `%APPDATA%\moq-studio`, and your
relay tokens and stream keys in the Credential Manager. The package has no browser sources.
Run it from a terminal with the flags below as
`"%LOCALAPPDATA%\Programs\moq-studio\moq-studio.exe"` in `cmd`, or
`& "$env:LOCALAPPDATA\Programs\moq-studio\moq-studio.exe"` in PowerShell.

Elsewhere, build it from source. The moq crates come from the `moq`
submodule:

```bash
git clone --recurse-submodules https://github.com/moq-dev/studio
cd studio
cargo run --release -p moq-studio --features capture,openh264
```

On Windows a release build opens no console window. From a terminal it still
prints there, but the prompt returns before it exits: `start /wait moq-studio
--help` waits in `cmd`, and `Start-Process -Wait -NoNewWindow moq-studio
--help` in PowerShell. Ctrl+C in that terminal, or closing it, still ends the
studio.

- With no arguments, the window reopens the last show, or on
  [first launch](#first-launch) creates one in the app's storage, and opens
  straight into the studio. Name a show to open it instead:
  `moq-studio show.toml`. A show is its scene file, created as a new show if
  it does not exist yet. Changes are saved to it a second after you stop
  editing, with no save step.
- Nothing is published until you [go live](#going-live) from the window, and
  you end the stream from it too. Until then the studio composes, previews,
  and records, and broadcast sources and guests play through the show's
  relays.
- Where a show streams is in Settings, Destinations (see
  [Destinations](#destinations)), kept beside the show. A flag sets one
  for a single run, over the show's own, and is never saved: `--connect` (the
  relay) with `--connect-token`, `--failover`, `--broadcast`, `--on-demand`,
  `--recordings <dir>`, where recordings go (by default beside the
  show, or your Videos/Movies folder for a show in the app's storage), and
  the guest flags. Use `--on-demand=false` to turn off a show's on-demand
  encoding for one run. Bare `--on-demand` turns it on.
- A failover relay publishes the same broadcast to a second relay under the
  same broadcast identity, so a viewer linked to both resumes from it when the
  first fails. A relay whose first dial fails when going live is not dialed
  again until the next Go Live: the health panel marks it failed, in red, and
  the log says why. Going live with both refuses a fixed `--connect-bind` port,
  since each relay's connection binds its own. To keep tokens off the command
  line, set `MOQ_CONNECT_TOKEN` for the primary relay and `MOQ_FAILOVER_TOKEN`
  for the failover. The failover token overrides the stored token only for
  the failover address in effect at startup. Switching to a different address
  uses that relay's own credentials.
  The stream's tracks claim their bitrate across every relay link, so the
  video follows the lowest estimate among relays still serving it and moves
  to the surviving relay's estimate when the first fails.
- Quitting while live ends the stream as **End stream** does: every track
  ends after its last pictures and sound, then each relay session closes once
  the relay has them, waiting up to about a second, so viewers and recordings
  on the relay see the broadcast end rather than cut off.
- `capture` adds camera, display, window, microphone, and system-audio
  sources, and listening to an audio scene. On Linux it links ALSA; add `pipewire` for
  PipeWire cameras, [system audio](#system-audio), and the
  [virtual camera](#virtual-camera)'s PipeWire node.
  `openh264` is the software H.264 fallback for a machine without a hardware
  encoder.
- `release` is what the packages build: `capture`, `openh264`, and the
  hardware codecs. The Flatpak adds `pipewire`.
- `cef` adds browser sources. The build takes CEF from `CEF_PATH`, which the
  dev shell sets on Linux, or else downloads it. On Linux the binary loads
  `libcef.so` from beside itself or from that `CEF_PATH`. On Windows the build
  needs [Ninja](https://ninja-build.org) on `PATH`, such as the one Visual
  Studio's CMake tools include, and copies CEF beside the binary, which needs
  it there to start. On macOS browser sources run only from the app bundle,
  which holds CEF's framework and its helper apps: build it with
  `packaging/macos/bundle.sh`, which the macOS packages ship with `cef`.
- On Linux, display and window sources capture X11 and XWayland by id. With
  `pipewire`, a display or window can also be picked in the desktop's
  screen-sharing picker, the only way to share a Wayland screen; see
  [Picked displays and windows](#picked-displays-and-windows).
- On macOS, a build from source is not an app bundle, so the camera,
  microphone, and Screen & System Audio Recording permissions are asked of,
  and granted to, the app that launched it, such as your terminal. Display,
  window, and system-audio sources need the last, granted in System Settings >
  Privacy & Security.
- The `--connect-*`, `--quic-*`, `--log-level`, and `--log-format` flags are
  [moq-cli's](https://doc.moq.dev/bin/cli). See `moq-studio --help`.
  `--log-format json` writes one JSON object per log line, for scripts.
  Studio warns about unrecognized `MOQ_*` variable names and keeps starting,
  so it can share a shell with `moq-relay`.
- `moq-studio --control <socket>` lets a script or an AI agent drive the
  window, and `--headless` runs it with no window at all; see
  [Driving the studio](#driving-the-studio).

## First launch

The first launch opens no dialog and runs no setup screen: the window opens on
a new show, **My Show**, already saved in the app's storage
(`~/.local/share/moq-studio/shows` on Linux,
`~/Library/Application Support/moq-studio/shows` on macOS,
`%APPDATA%\moq-studio\data\shows` on Windows), with one empty scene. While it
opens, the studio picks its canvas: 1080p at 60 fps when a hardware encoder
keeps up with it over a short burst of moving frames (three quarters of each
frame's period at most, leaving the rest for sources and the compositor), and
1080p at 30 fps otherwise. If the system has a default microphone, the show
hears it as **Mic** in the sound. Its recordings go to your Videos folder.
Change the canvas in Settings, Show, and where recordings go in Settings,
Recording (except from the Flatpak's menu entry).

While the scene has no layers and the picture is editable, it shows the quick
start (on air, only on a scene open off air): one click on **Camera** (naming the camera it adds), **Screen**
(on macOS before Screen Recording is allowed, it asks for that first), **Media** (an image or video file; its dialog lists only the types the studio shows, while a dropped file is
checked by what it holds), or **Web / Text** (a web address, or a
text to edit) adds the scene's first layer, and the picture becomes the scene. Builds without browser support show a direct **Text** card instead. The Screen card names the display it will add, or says **Pick a display** when the desktop chooser is required. Anything dropped or
pasted on the picture lands there too when that input is supported (see
[Dropping and pasting](#dropping-and-pasting)).

The go-live sheet times the encoder again before you go live, and offers a
smaller canvas if it cannot keep up (see [Going live](#going-live)).

## Your shows

Every later launch reopens the last show you had open. If it is gone, the
studio reopens the most recent one still there, or else the last one saved in
the app's storage, and creates a new show only when there is none. If the show
cannot be opened, the studio creates a new one and says why. The show's name
in the title bar opens its menu, which
lists the other shows you have opened, the latest first, with when each was
last live under the pointer, and:

- **New show** creates another show in the app's storage, named **My Show 2**
  and so on, and opens it.
- **Open show file…** opens any scene file, where it is.
- **Rename show…** renames the show's scene file and its stream settings, and
  opens it again. Its recordings keep their names.
- **Export show copy…** saves the scenes as a scene file of its own, to share
  or keep under version control. In another folder, each file a source reads
  is named from the root, so the copy reads the same files. Its stream
  settings stay with the show. Choose another name if the destination is
  open or already has a matching `.stream.toml` file.

Each but the export ends the open show as quitting does (saving it, finishing
a recording, and letting go of its relays, sources, and keys) before opening
the next, so they are dimmed while the stream is on air or going on or off:
end the stream first, or while a copy is being written. A show that cannot be
saved, because its scene file changed outside the studio, stays open and says
so, and one that cannot open brings back the show you left, saying why. If no
show can be opened, Studio keeps the window open with the full error and
**Copy error** and **Quit** buttons. A renamed show that cannot open keeps its
new name, and a new show opens in its place, saying why. The list is yours,
kept with the app's settings rather than beside any show.

When Studio cannot start before it has a window, macOS and Windows show the
full error in a native alert when launched from their desktop. A terminal,
redirected log, headless launch, or control client gets the error on stderr and
never waits for an alert.

Two studios can share a folder of shows, but only one at a time has a show
open. A second one neither opens, writes, nor renames it, and says it is open
in another window; launched with no show named, it waits for the last show to
close there, then opens it, or shows an error if the show was renamed or deleted
there. Each locks a `.<show file>.open` file beside the show
while it has it open, which the system unlocks when the studio ends, even in a
crash; the file itself stays, and needs no cleaning up. So Studio refuses to
open a show from a folder it cannot write unless that lock file is already
there. A studio from before this kept a `.moq-studio.lock` in the folder too,
which nothing uses now.

## The window

The studio opens to one **Studio** workspace: the program, in a neutral frame
tagged **OFF AIR** until you go live, then a blue one tagged **ON AIR**, which
you edit where it shows (see [Studio](#studio)), with its layers in a rail on
the left and the inspector on the right. The title bar and
the slim strip along the bottom stay on every page, so the scenes and the
sound never leave the window while you are on air. Beside **STUDIO** in the
title bar, **MODS** is always there, where you switch on the features most
streamers never use (see [Mods](#mods)). Audio scenes & routes adds the **MIX** page.

Blue, the studio's accent, means on air (and marks what is picked or switched
on), amber anything off air, muted, or degraded, and red an error, such
as a failure or a clipping meter. An icon-only button names itself, and its
key, under the pointer.

The **title bar** is the window's own: drag it to move the window,
double-click it to maximize, and drag the window's edges to resize it. On
macOS the system's buttons and edges stay. It holds, from the left:

- The show's name. Its menu has the scene file's path, [your
  shows](#your-shows) with New show, Open show file, Rename, and Export a
  copy, **Copy the selected layer**, and **Paste**.
- Undo and redo, each naming under the pointer the edit it would step, and
  the history (the clock), which lists the last 100 edits since the show
  opened, newest first: pick one to undo or redo back to just after it.
- **STUDIO**, **MIX** when Audio scenes & routes is on, and **MODS**.
  In a window too narrow for tabs, one button names the current page and
  lists all the pages.
- On Studio, **Layers**, which opens and closes the rail of layers, giving the picture its room, and **Editable**, which locks the picture
  against clicks and drags (reading **Locked**) so nothing on air moves by
  accident; the inspector, the layers' rows, and the keys still edit. Both
  are kept on this computer.
- The health dot shows the stream's worst grade at a glance. It pulses
  amber while the stream is degraded. Click it for the
  worst problem first, then each destination, the uplink, and the
  encoder, and **Details** for the [Health](#health) window. Off air it reads
  **Ready** once the show has a relay, and **No relay** until then; when the
  check going live waits on fails, it says what failed in amber, such as
  **Encoder too slow**, and its popover offers the fix. If a camera or
  broadcast in a live scene [stops sending pictures](#a-picture-that-stalls),
  the dot counts affected layers, for example **1 layer stalled**.
- **● REC**, which starts or stops a [recording](#recording) from any page,
  with the picks in Settings, Recording. While recording it reads **■** and
  how long it has been recording, with a pulsing ring around the square.
- The live control: **GO LIVE** off air (see [Going live](#going-live)); on
  air, **LIVE** and how long the stream has run, which asks before it ends
  the stream.
- The gear, which opens [Settings](#settings).
- Minimize, maximize, and close, except on macOS.

The **strip** holds:

- A **pad** for each scene, its picture redrawn a few times a second, with its
  name, its hotkey, an ON AIR tag on the scene on program (before going live,
  ringed in blue untagged, as the stream opens on it), and an EDITING tag on
  the scene open off air. Click a pad to take its scene on air by the show's
  transition (see [Transitions](#transitions)). Clicking the scene already on
  air goes back to editing it live.
  Right-click a pad, or click the **⋯** that shows while the pointer is on
  it, to take its scene, **Edit off air** (see [Off air](#off-air)), mark it the
  safe scene, rename it, duplicate it, move it left or
  right, or remove it. **Duplicate** adds a scene after it showing the same
  sources, so an edit to a source's look shows in both (a scene drawn in it
  stays one picture). A pad ringed
  in red says what just failed on it under the pointer. The last pad, **+**,
  adds an empty scene and switches to it, showing its quick start: it takes
  it while nothing uses the program, and opens it off air while the stream,
  a recording, or a virtual camera runs, so nothing blank reaches them.
- The **panic key**, shown once a scene is marked safe or the stream is on
  air (or going on), amber and named for the safe scene: it mutes every
  microphone and every guest (their camera's sound and their screen's), hides
  every always-on-top layer, whatever it shows, in one edit undo takes back,
  and cuts at once to the scene marked safe, if one is. Other remote feeds and
  media stay on. Its key works whether it shows or not. Mark one from its
  pad's menu.
- A row for each sound the stream carries: its mute, its name, its volume as
  a slider over its meter (double-click for 0 dB), its level in dB, and a
  gear opening its options, saved as they change: **Monitor in headphones**,
  which plays that sound alone on Listen's output in place of anything else
  Listen plays (a build with `capture`), its **Delay**, and its **Pan**. A
  microphone or system-audio sound's gear options also have **Filters** for noise suppression,
  a noise gate, a compressor, a limiter, and ducking. These run before bus gain
  and mute, and other sounds stay unfiltered. Then the **STREAM** meter of the audio scene on program, with **Listen** (the
  headphones) to hear it (see [Audio scenes](#audio-scenes)).

| Page | Use it to |
| --- | --- |
| STUDIO | Edit the scene on program, or the one open off air, shown in the middle, with its layers and what can be added on the left and the inspector on the right (see [Studio](#studio)). |
| MIX | Ride each sound's fader and mute it, open its strip for its pan and delay, and send each sound and audio scene into audio scenes, from dots under the strips or as a matrix under **Routes**. Add, rename, reorder, and remove audio scenes, put one on the stream, and listen to one on the output you pick (see [Audio scenes](#audio-scenes)). The program shows small in the strip's place for the sound. |

The layout follows the program's shape and the window's size, giving the
picture the most room it can. A landscape program sits above the strip; a
portrait one moves the pages, while there are several, to a sidebar on the
left and the scenes and sound to columns beside the picture; and a narrow
window stacks the scenes, the panic key, and the sound under the picture. The window is at least 640x600.

A message about what the last action did shows over the bottom of the page
for a few seconds, an error a little longer. A failed save, such as one
refused because the scene file changed outside the studio, shows over its top
until one succeeds.
An error with a place shows there instead: on the layer's row and in the
inspector, on a scene's pad, or in Add, for ten seconds or until the next
edit there succeeds.

### Studio

Studio edits the scene on air as viewers see it: every change is live at once,
unless a scene is open [off air](#off-air). **Editable** in
the title bar locks the picture against clicks and drags while you would
rather not touch it, and **Layers** hides the rail on the left to give the
picture its room. What a scene draws is a stack of **layers**, each placing one source.

**Layers**, in the rail on the left, lists them front first: **Always on
top**, while it holds a layer, drawn over every scene on program and staying on through a cut or
transition (a downstream keyer for a logo or a lower third), and **This
scene**, the edited scene's own: the one on program, or the one open off air. Each row has an icon for the source's
kind, its name, what it shows, and its eye, which shows or hides it. A lock shows on a locked row,
and on the selected or pointed-at one to lock it. A dot says a source is not
live, such as starting, stalled, offline, ended, or failed, with the words on
hover, and an error on the layer replaces what it shows, in red. A camera or
broadcast whose picture [stalled](#a-picture-that-stalls) has an amber badge.
Click the badge to see what happened and how to fix it. Click a row to
select its layer, drag it up or down its group to restack it, and
right-click it for its menu: hide or show, lock or unlock, bring it forward
or send it backward, keep it always on top or move it into this scene,
duplicate it, or remove it. When the same source is shown in several layers,
the row says **shared ×N**. **Add a layer** (A) opens Add.

**Add** opens over the picture, titled with the scene it adds to, as one
row of buttons: **Camera**, **Screen**, **Window**, **File**, **Web page**,
**Text**, **Color**, **Microphone**, **From the show**, and, while guests are
on (**Guest rooms** is on in MODS), **Guest**. A button that needs a
choice opens its one picker under the row; a click on a pick adds it under
its own name (numbered past one already taken), which closes Add with the new
layer selected; undo or Delete takes it back. Drag a card onto the picture
instead to place it where you let go. Escape, the close button, or a click
beside it closes Add. Adding a camera, screen, window, or microphone the show
already has, by its device id, adds a layer of that source rather than a
copy. Removing a layer from its menu or with Delete, or removing the scene
holding it, also removes its source in the same undo step once no other layer
uses it. A broadcast, such as a guest's, stays.

- **Camera**, **Screen**, **Window:** this machine's devices, listed afresh
  each time Add opens. On a Wayland desktop, Screen and Window open the
  desktop's own picker instead, the only way to capture one there, and add a
  layer called **Screen** or **Window** (see
  [Picked displays and windows](#picked-displays-and-windows)). A kind that
  cannot be listed says why, with **Try again** to list it once fixed. On
  macOS, Screen, Window, and Microphone's system audio offer **Allow Screen
  Recording** until it is allowed, and a permission you refused offers **Open System Settings**.
- **File** opens the system's file dialog, and the file lands as a dropped
  one does (see [Dropping and pasting](#dropping-and-pasting)).
- **Web page:** a web address adds the page, in a build with `cef` (others
  say they cannot). A bare public domain uses `https://`; a localhost, LAN,
  private IP, or `.local` address uses `http://`.
- **Text** adds a lower third to edit in the inspector at once; **Color** picks a color to
  add behind everything.
- **Microphone:** each microphone, and [system audio](#system-audio), with a
  level meter so the one that moves when you talk is the one to pick. A sound
  has no layer: it joins the audio scene on program.
- **From the show** puts another scene inside this one. It also offers
  broadcasts no layer shows, such as a guest's while the room is down.
- **Guest:** with a room, type a name and **Invite** to show that guest's
  join link as a QR code to scan, with a button to copy it. Each guest is a
  card with their live picture, which a click adds to the scene or a drag
  places on the picture like any source. The card says which scenes show them
  and whether the stream hears them: **Hear** sends their sound to the stream
  without placing them. Its ⋯ menu, or a right click, makes **New link**,
  shows the link again, takes them out of every scene (**Remove from
  scenes**), or removes their source for good. A token the studio cannot
  renew shows as **Not renewing** on the card of each guest it affects.

Where a new picture goes: the first fills the canvas; one added while
nothing covers the canvas fills it behind the smaller layers already there;
one added over a layer covering the canvas lands as a picture-in-picture,
30% of its width, in the first corner clear of the others (bottom right,
bottom left, top right, then top left), or bottom right if none is clear; a
color goes behind everything;
a web page lands at its own size, or, if larger than the canvas, shrunk to fit
and centered; and text lands as a lower third, in from the bottom left corner. With **Both at once** on, it is placed so in
each picture, whichever is edited; where one would put it behind and the
other in front, it goes in front as a picture-in-picture in both, in each
picture's first clear corner. Either way its picture is cropped evenly to the
shape it is given there, never squeezed, except a display or window the
system's picker chooses, whose shape isn't known until it shows: it is left
uncropped, and the portrait picture fits it whole.

On the **picture**, click a layer to select it, drag it to move it, and drag
its edges or corners to resize it (see [Placing layers](#placing-layers)). A
locked layer stays put: clicks and double-clicks pass through it to what is
under it. A small toolbar beside the selected layer offers what acts on the
picture:
**Crop**, or a double-click on the layer, after which dragging an edge trims
the picture without scaling it and dragging inside moves the picture under
the frame, with the whole picture outlined; **Fit**, as large as fits on the
canvas, keeping its shape; **Fill**, covering the canvas, keeping its shape
and cropping the rest evenly; **Interact**, on a web page; **Lock**; and
**Remove**. Right-click a layer for its row's menu, or the picture elsewhere
to add a layer, paste, or set **Snap**, **Grid**, and the grid's spacing. A
double-click or Escape ends cropping, Escape then the selection, and Delete
or Backspace removes the selected layer, unless it or the picture is locked;
undo brings it back.

**Interact** passes the mouse and keyboard to the selected layer's web page
alone, even where another layer is over it. Right-click the page in Layers
to choose **Interact** even while the picture is locked. Escape or **Stop**
ends it.

The **inspector** stays on the right, so selecting or letting go of a layer
never opens or closes it. With no layer selected, the **Inspector** tab shows
how to select one. Select a layer on the picture or in Layers and the tab
takes the layer's name, shortened to leave room for ×. That button, Escape,
or a click on the picture away from every layer lets go of it. It shows the
essentials first:

| Control | Use it to |
| --- | --- |
| Source | Show another of the show's sources in the layer's place, keeping its place, shape, and look, from a dropdown of each with its kind's icon. Under it, whether the source is live: a camera or broadcast without a new picture, or a microphone or system audio without new sound, for a second reads as stalled; a broadcast says how far behind it plays, and a web page whether it is copied on the GPU or, as a fallback, uploaded from memory, saying why. A media file reads as ended once it plays to its end without looping: **Play** plays it from its start, **Stop** stops it at once, blank and silent, until played again, and **Reload** reads the file again; **Reload** restarts a web page, and opens a picked display or window again, as after the picker was cancelled or sharing stopped. For text, its words, font size, colors, padding, and background. |
| Shape | Pick its outline, square, rounded, circle, or arch, give it a **Border** inside that outline and the border's color, and give it a soft **Shadow**, which follows the outline and is the layer's first drop shadow filter. |
| Opacity | Fade the layer, as its first opacity filter. |

**More**, closed until you open it, holds the rest, and stays as you left it
from layer to layer:

| Section | Use it to |
| --- | --- |
| Position | Type or drag its position and size (**X**, **Y**, **W**, **H**). |
| Crop | Trim it, in percent off the top, right, bottom, and left (**T**, **R**, **B**, **L**). |
| Filters | Add, order, set, and remove filters, or copy and paste them after the source's own filters. |
| Its source | See what the source is and set its own crop and filters, which apply before the layer's on every layer showing it. |

A scene's own settings are on its pad's menu: take it, edit it off
air, mark it **Safe**, pick the show's **Transition**, also in Settings, Show
(see [Transitions](#transitions)), rename, duplicate, move, or remove it.
**Remove** takes any scene, the one on air included: that one goes after the
next scene that can go on air takes its place at once, or a new empty scene
when none can. It asks first while you are live or when the scene holds more
than one source, and otherwise removes at once; either way it is an edit, so
undo brings it back. Removing the show's last scene empties it instead, keeping
its settings, so a show always has one scene, and its quick start. Tab to a
pad and press Delete or Backspace to remove its scene the same way; with a pad
focused, the keys leave the selected layer alone. An undo never removes a scene on
air, even one an edit added; cut away from it first. In a narrow window, the
inspector is a tab beside Layers.

### Off air

**Edit off air**, in a pad's menu, opens its scene on Studio without taking it:
the frame turns amber and reads OFF AIR, and the program shrinks to a corner
beside a banner. **Take it live** puts the scene on air by the show's
transition; **Back to live** goes back to editing the scene on air. Any scene
opens off air. One viewers see anyway, still
leaving program in a transition, recorded on its own, or shown
by a scene they see through a scene source, reads NOT ON PROGRAM instead, and
the banner says how they see it, since an edit reaches them. Off air, Layers
lists the scene's own layers alone: the always-on-top ones are drawn on
program, so editing them, or keeping a layer always on top, waits for **Back
to live**.

### Command palette

**Ctrl+K** (**Cmd+K** on macOS) opens a search box over any page that runs
anything the studio can do. Type a few
letters of what you want, pick a row with the arrows or the pointer, and
press Enter or click it; Escape, a click outside it, or Ctrl+K again closes
it. It lists:

- Every action a [hotkey](#hotkeys) can do, by what it is for, each with the
  key bound to it: going live, ending the stream, the panic key, recording,
  taking each scene, and muting or unmuting each sound. One
  that cannot run now, such as **End stream** off air, is left out of the list
  as it opens; typed for, it comes last, dimmed, saying why. **Go live** does
  what GO LIVE does and **End stream** asks first, as clicking the clock
  does; the rest act at once, as their keys do.
- Selecting each layer of the scene Studio edits, by its source's name.
- Adding a camera, screen, window, or input: opening the palette lists them,
  each a row of its own once found, added as Add adds it. **Add a source**
  opens Add.
- The pages, each Settings pane, and each setting by its name, such as
  **Frame rate** or **Room key**, which opens its pane at that setting.
- Undo and redo, naming the edit, and the stream's health in detail.

A row is found by the words of its name, what it is for, and a few more it
answers to, such as `fps` for the frame rate or `mic` for a mute, so `mute
desk` finds **Mute `desk`**.

### Going live

Off air, the studio checks in the background what going live needs: whether
the encoder keeps up with the canvas (timed over a short burst of moving
frames, keeping up when a frame takes at most three quarters of its period),
and whether the relay connection can carry the stream. A show going out in both formats
times both encoders at once, each its own picture, and needs two videos'
bitrate. Each [RTMP or WHIP server](#more-destinations) switched on adds its own
upload, sound included. The check runs again whenever the canvas, the relays, a
token, those servers, or
the network path changes (a relay's session reconnecting), never on a timer,
and its result stays quiet in the health dot unless it fails.

**GO LIVE** then:

- goes live at once when the check passed;
- opens a popover under it while the check runs, showing each part as it
  finishes, and goes live as soon as it passes;
- opens the popover with what failed when it fails, as one sentence and its
  fix, such as **Send 720p instead**, which changes the canvas and checks
  again, **Open Destinations** for a rejected publisher token, or **Check again**.
  A publish-only token skips the viewer speed test and says so while keeping
  **Go live** available. A failed check never stops you: **Go live
  anyway** goes live past it;
- on a show with no relay yet, asks for one in the popover: its address and
  token, then **Go live now**, which saves them to Settings, Destinations,
  checks, and goes live once the check passes. Next time GO LIVE starts at
  once.

The popover also shows each relay and its state, such as *Connected, 18 ms
away*, and each RTMP and WHIP server with a switch, and its button counts
them all, such as **Go live to 3**. Going live dials each relay, failing with why if none answers within
15 seconds, then opens the program's encoders and announces its broadcast.
Each time on air is a broadcast of its own. On air, the live control is the
clock; click it to see the redacted relay and broadcast path, which **Copy**
puts on the clipboard, then **End stream** to end the stream, handing the relays its
tail first, as quitting does, or **Keep live** to stay on air. The **Go live**
and **End stream** hotkeys act at once, going live without waiting on the
check, though never to a destination edit that has not saved yet: the Go live
hotkey refuses, saying why, until it does.

### Destinations

Settings, Destinations holds where the show streams, saved in
`show.stream.toml` beside `show.toml` rather than in it, since a scene file is
meant to be shared:

- **Relay**, the one the stream goes to, and its **Token**. A token goes only
  to the address it was typed beside: editing the address clears it.
- **Broadcast name**, the path on the relays, `studio` until set.
- **More destinations**, the RTMP and WHIP servers it goes to beside the relay
  (see [below](#more-destinations)).
- Under **Advanced**, which says what it holds while closed:
  - **Failover relay** and its token: a second relay the same broadcast goes
    to.
  - **Encode only while someone watches** (on demand), which encodes the
    canvas size only while someone watches (see [Output](#output)).

Every change saves on its own, with no Save button: a toggle at once, and
text once no field of the pane is being typed in (a click elsewhere, or
closing Settings), so a relay is never dialed at a half-typed address. A change that
cannot be saved, such as an address that is not a URL, says why under the
pane and waits for your next edit. Settings, Guests saves the same way.

Tokens are kept in the system's credential store (the Secret Service on Linux,
the login keychain on macOS, the Credential Manager on Windows), one per relay
address, never in a file: a `?jwt=` typed into an address moves there when
saved. Without a credential store, a relay that needs no token still
connects, and saving a token says why it cannot. A setting a flag sets for
this run says so, and is not editable there. A change applies the next time
you go live. A new relay or token is followed for broadcast sources and
guests at once off air, and once the stream ends on air. The recordings
folder (Settings, Recording) and the guests' room (Settings, Guests) are kept
in the same file, as `recordings`, `room`, `room_key`, `join_page`, and
`guest_expiry`, and so are the RTMP and WHIP servers, as `destinations`. Studio reads the file as the show opens
and replaces it as you change a setting, so edit it by hand only while the
show is closed.

### More destinations

The show can go live to any number of RTMP, RTMPS, and WHIP servers along with
its relay, all at once. **RTMP** or **WHIP** in Settings, Destinations adds one:

- **Server address** and **Stream key** for RTMP. An address pasted with its key
  on the end is split. A WHIP server has one **Address**, all of which is kept
  as a secret, so the window and the stream file show only its host. A server
  that wants a bearer token beside its address does not work yet.
- **Quality**, a size, frame rate, and bitrate that common servers take, from
  720p30 at 3 Mb/s to 1080p60 at 6 Mb/s, each with a keyframe every two seconds
  and a constant bitrate. **Adjust** changes any of them, and the codec: H.264
  unless you pick HEVC or AV1 for a server that says it takes them.
- **Picture**, with **Both formats** on or a show with a portrait picture:
  landscape, or portrait, which waits until the show has one.
- **Audio** for RTMP and RTMPS defaults to Opus. For a server that requires AAC,
  choose **AAC** on macOS or Windows. Studio uses the system AAC encoder. On
  Linux the form explains why AAC is unavailable. If you open a show saved
  with AAC there, that destination stops with an error and the others keep
  streaming. WHIP and the relay always use Opus.

The stream file stores `audio = "aac"` under the corresponding
`[[destinations]]` entry. Leaving it out selects Opus.

Its switch, there and in the Go live popover, says whether going live sends to
it. A show must still have a relay to go live, and a server never holds that up:
each is dialed once the stream is live, and one that cannot be reached is
dialed again until it can. One that refuses the stream before it ever took any,
such as for a wrong key, is not: it says why in the health dot and in Settings,
and is tried again once you change it, or switch it off and on. On air, adding,
changing, switching, or removing one applies at once, and leaves the rest alone.
A server that stops reading drops its own frames only.

Servers with the same quality and picture share one video encoder, and it runs
only while one of them reads it. Servers using the same audio codec share one
audio encoder across picture sizes and formats. A picture of another shape than the canvas gets
black bars rather than stretching. The frame rate is at most the canvas's. A
constant bitrate is held by spending more on easy pictures, so a still one can
still come in under it, and NVENC only caps it.

Keys are in the system's credential store, like tokens, and removing a
destination forgets its key. If the store cannot be read while on air, such as
once it is locked, each server goes on with the key it had. Two shows whose stream files are copies of each
other name the same keys, so removing a destination from one forgets its key for
both.

### Settings

The gear opens Settings, one window over the pages: the categories down the
left, and the one picked on the right. Each line of help names what the
setting costs. Every pane saves as you change it; Escape or a click outside
closes it.

| Pane | Use it to |
| --- | --- |
| Show | Pick the canvas size as 720p, 1080p, 1440p, or 4K, with the upload each wants, or **Custom** for exact numbers, and the frame rate as 30, 60, or **Custom**. With **Both formats** on, pick the format, landscape or portrait, which swaps the canvas's sides, and **Both at once**, which sends a portrait picture beside a landscape one (see [Both formats at once](#both-formats-at-once)), the canvas size then covering both pictures. Saved in the scene file, and undone like any edit. |
| Destinations | Set the relay, its token, and the broadcast's name, add [RTMP and WHIP servers](#more-destinations), and under **Advanced** the failover relay and on demand (see [Destinations](#destinations)), and turn the program's [virtual camera](#virtual-camera) on. |
| Recording | Change or open the recordings folder, and pick the picture a recording holds, and its audio scene with **Audio scenes & routes** on, and whether each source records a file of its own too (see [Recording](#recording)). |
| Hotkeys | Bind keys to go live, end the stream, cut to safety, record, take scenes, and mute sounds (see [Hotkeys](#hotkeys)). |
| Guests | With **Guest rooms** on, set the room guests join, its key, the join page, and how long a link lasts (see [Guests](#guests)). |

On air, a new canvas size or frame rate
asks before it applies, since the video pauses while the new encoders open. A
new frame rate also reconnects each RTMP or WHIP server whose own changes with
it, and the question says how many.
The encoders themselves, the sessions open, and each one's work are in the
[Health](#health) window.

### Mods

The **MODS** page, always in the title bar, has a card for each feature most
streamers never use: a picture of what it adds, its name, who it is for, and
its switch, each off until you switch it on. While one is off, no page, menu,
hotkey list, palette, or Settings pane shows it. Switching it on shows its
UI at once, and its card's **Show me** goes where it shows and lights what it added for a
moment. The palette finds each mod by name, turning to its card.
`just mod-pictures` renders the pictures from the window's views, which the
studio carries built in:

| Mod | Adds |
| --- | --- |
| Guest rooms | Settings, Guests, and Add's **Guest** button (see [Guests](#guests)). It stays on while the show has a room; clear the room to switch it off. |
| Audio scenes & routes | Audio scenes and their sends, on the MIX page (see [Audio scenes](#audio-scenes)), and the audio scene a recording carries. Off, the show has one audio scene, the stream's, which every sound feeds and the recording holds. |
| Both formats | A portrait show, and going out in both formats at once (see [Both formats at once](#both-formats-at-once)). |

Switching one off turns its feature off: the show then sends what it would
without it. An edit it makes to the show is one undo takes back: audio scenes
fold into the stream's, which keeps what it plays and takes every other sound,
even one sent nowhere, muted, so the stream sounds the same; a portrait show turns to landscape, asking
first on air as a new canvas does, and a show going out in both stops
sending the portrait picture. A page the mod added turns back to Studio.

Your mods are kept on this computer, beside your hotkeys, not in the show.
A show that uses one, such as one with audio scenes or a sound the stream
leaves out (other than a guest waiting under Add), switches it on
as it opens, and so does an undo that brings the feature back, so
a feature never changes what goes out while its controls are hidden.

### Scene sources

A **scene source** draws another scene as one picture, which a layer places,
scales, crops, and filters like any other: a lower third built once and shown
in every scene, or a whole layout shrunk into a corner. Add one from Add's
**From the show**, which lists the other scenes.

A nested scene is drawn at the canvas size, transparent where it draws
nothing, once per frame however many layers show it, and only while something
drawn shows it. A media file in a nested scene set to restart starts over when
the scene showing it goes on program.

A scene cannot draw itself, even through other scenes, so an edit that would
is refused. Renaming a scene renames what its scene sources draw, and removing
one removes them, with the layers showing them.

### Transitions

| Transition | What it does |
| --- | --- |
| Fade | The incoming scene fades in over the outgoing one, at an even pace. |
| Slide | The incoming scene pushes the outgoing one off the canvas, both moving left, right, up, or down. |
| Wipe | An edge sweeps across the canvas left, right, up, or down, uncovering the incoming scene behind it. |


A slide or wipe eases in and out. A transition is drawn on the program
clock, so the stream and a recording show the same frames of it, and taking
another scene while one runs starts from the scene it was heading to. A
transition set to 0 ms is a cut.

### Placing layers

On Studio, click a layer of the scene on program, or an always-on-top one, to
select it, drag it to move it, and drag its edges or corners to resize it. A
drag snaps edges and centers to the canvas's edges and center, to the other
layers shown, and to the grid while **Grid** is on, drawing a guide through
what it lines up with. A moved layer also snaps to the spacing of its
neighbors, marking the equal spaces. Hold Ctrl (Cmd on macOS) to drag without
snapping, or turn **Snap** off, in the picture's right-click menu. Resizing a
camera, display, window, image, media file, or broadcast keeps its
shape, and resizing anything else does not; hold Shift to flip that. Click the
picture, then the arrow keys nudge the selected layer a pixel, or ten with
Shift held, and a held key undoes as one step; a locked layer stays put. The
snap and grid settings are kept per user, with the [hotkeys](#hotkeys), not in
the scene file.

Layers showing the same source share one capture and the source's look wherever
they are shown. Each layer's own crop and filters apply after its source's.

Undo (Ctrl+Z) and redo (Ctrl+Shift+Z or Ctrl+Y), in the title bar, step
through the history, and a drag undoes as one step; on macOS each shortcut
uses Cmd in place of Ctrl. **Copy** (Ctrl+C) takes the selected layer with the
source it shows; **Paste** (Ctrl+V) adds it in front of the selected layer's
group, or the scene on program, in this studio or another. Pasted where the
same source exists under the same name, the layer shares it. Otherwise
the source comes along, renamed if its name is taken. Copied filters paste
onto the selected layer, after its own. The clipboard holds text in the scene
file's format.

### Dropping and pasting

Drag a file from a file manager onto Studio's picture and it becomes the kind
of layer it holds, where you let go: a PNG or JPEG becomes an image layer, and
a video or sound file a media layer, each at its own size, no larger than
half the canvas, in front of the edited scene, and selected. A sound alone
has no picture, so it is only sent to the audio scene on program, as anything
with sound is. While the drag is over the window, the picture outlines
where the layer will land and names what it will become. A file dropped on an image or media layer of its own kind asks whether
to replace that layer's file, which every layer showing its source shows, or
add a layer. Dropped anywhere else in the window, or on another page, it lands
in the middle of the edited scene.

A file the studio cannot play says why at the bottom of the stage. The file is
read before it is placed, in the background, so a large video holds up nothing
while it is read.

A dropped file outside the scene file's directory is copied there, since
sources name files relative to it: `logo.png`, or `logo 2.png` beside a
different `logo.png`, while a copy already there with the same contents is
reused. One already under that directory is named where it is.

**Paste** (Ctrl+V, or the picture's right-click menu) does the same at the
pointer, and the title bar's **Paste** at the scene's center: files copied in a file manager; a picture, such as a screenshot,
saved as `Pasted picture.png` beside the scene file; and a web address, as a
web page layer the size of the canvas, shown at half that size.

The window hears drops on Windows, macOS, and X11. On Wayland, paste instead.
Studio reads pictures and files directly from the Wayland clipboard when the
desktop supports data-control and through XWayland otherwise. Paste web
addresses on every platform, since the window cannot take them by drag.

A broadcast source subscribes through the show's relays, on air or off,
over sessions of their own that only subscribe. It plays its broadcast
through the first relay while that relay has a route to it, and
through the failover otherwise, so a publisher restarted behind only the
failover replaces the first relay's copy once that copy ends. It plays the
best video and audio its catalog lists, switches when the catalog changes, and
comes back on its own when the publisher restarts. While it is offline, or
once a new stream replaces the one it played, it shows nothing until the new
stream's first picture, rather than freezing on the last one. A broadcast
without video but with an image shows that image and never reads as stalled, since it sends
a picture only when it changes.

A broadcast source, including a guest, uses the publisher's timestamps to
keep sound and picture in sync. Like `moq play --delay auto`, Studio adjusts
the delay for network jitter and encoder timing, up to 10 seconds. Without
audio, the picture plays 100 ms behind. The inspector's Source section shows
the current delay.

When the delay changes, audio can speed up or slow down by up to 10%.
If sound stalls, the picture keeps playing. When sound returns, Studio skips
audio more than 200 ms late and plays the rest a little faster to restore
lip sync. When the publisher marks a pause, Studio carries the quiet background
sound through the pause until speech resumes. If the picture stalls,
the canvas holds the last picture and sound keeps playing.

### Both formats at once

A landscape show can go out in portrait too, for phones, beside the
landscape picture for desks and TVs: switch on **Both formats** on the
[MODS](#mods) page, then **Both at once** in Settings, Show. Each scene then has two
arrangements of the same layers, and the studio draws, encodes, and sends both pictures.

Turning it on is one edit you can undo, and starts each portrait arrangement
from the landscape one. The largest picture, covering a quarter of the canvas
or more, is the main one: it is cropped to the top 60% of the portrait canvas,
with the largest camera stacked under it, cropped to fill the rest, or fitted
there keeping its outline if it has a round or rounded shape. Without a
camera, the main picture covers the whole portrait canvas. A backdrop covering
the landscape canvas covers the portrait one, cropped, but a web page
covering it, mostly see-through, is fitted whole and is never the main
picture, nor is text, which is never cropped. What sits on the main picture, such as a lower third or a logo, keeps
its place on it. A layer set anywhere else keeps its place on the turned
canvas, scaled to fit. A layer showing another scene shows that scene's
portrait arrangement in the portrait picture, tall as the portrait canvas is,
so its place there is shaped for it: one covering the landscape canvas, such
as a scene of overlays, covers the portrait canvas whole rather than being the
main picture, and one set anywhere else keeps its place, as wide and as much
taller as its picture turned.

Studio edits one picture at a time: **Landscape** or **Portrait** under the picture picks which, and the other
shows small beside it, where a click edits it instead. A drag, Fit, Fill, the
inspector's X, Y, W, H, and crop all place the layer in the picture edited,
and leave its place in the other alone, even one fitted there from its
landscape place.
Each scene's pad shows the pair.

A layer is shown in both pictures, or only in one: **Format** in its
inspector, and the chip under the pictures naming the selected layer, picks
**Both**, **Landscape**, or **Portrait**. A layer shown only in landscape keeps
no portrait place. Switching **Both at once** off removes every layer shown
only in portrait and forgets every portrait place, as one edit.

Only a landscape canvas turns: picking Portrait in Settings, Show, switches
Both off. The portrait picture goes out in the program's broadcast, beside
the landscape picture (see [Output](#output)), so one link serves both: a
player picks the one shaped like its screen.

### Audio scenes

Switch on **Audio scenes & routes** on the [MODS](#mods) page first. Audio from every source is mixed whether or not its scene is live, and cuts
never change it. A collection has one or more **audio scenes**, each the sum
of the sounds it holds and of the audio scenes it holds: for example a "Mics"
audio scene holding every microphone, which both a "Stream" audio scene (Mics,
without music you may not broadcast) and a "Headphones" one (Mics and the
music) hold. A sound an audio scene reaches more than one way plays in it
once, and an audio scene never holds itself, even through others. Add,
rename, reorder, and remove audio scenes on the MIX page.

The MIX page is a mixing desk. Each sound has a strip: its name, a meter, a
fader for its gain in decibels (unity is marked, and a double click returns
to it), its gain to read or type, and its mute, which turns amber while it
is on. These apply in every audio scene holding the sound. Click a sound's
name to open its strip to its gain, pan (a double click centers it), delay,
capture filters, and the audio scenes it is heard in; the other strips narrow
beside it
rather than hide. Each audio scene has a strip after the sounds with
**Listen** and its meter, on the same scale, which reads the audio scene as
**Listen** plays it. A meter's top is full scale,
where its last segment turns red to warn of clipping.

Under each strip is a dot for each audio scene, marked with its initial:
filled where the strip is sent into it, the accent's color for the one the
stream carries; ringed where it is heard there only through another audio
scene; and faint where it is not heard. A click sends it in or takes it out.
An audio scene shows a dash under its own strip and under any it holds, which
it cannot be sent back into. **Routes** shows the same sends as a matrix, a
row for each sound and audio scene and a column for each audio scene, with
what each one holds at its foot.

A source added from Studio's Add, or pasted, is sent to the
audio scene on program, so it is heard at once. The audio scene on program is
tagged **Stream hears this**; **Put on stream** on another's strip puts that
one on program instead, and switching it, or editing an audio scene, never
drops or repeats audio. **+** after the audio scenes adds one, holding
nothing. Right-click an audio scene's strip, or its column under **Routes**,
to rename it, move it left or right, or remove it. A recording holds the
audio scene on program unless Settings, Recording picks another, such as one keeping music the stream leaves out, which is tagged
**In the recording**. Switching it while recording never drops or repeats audio.
The audio scene on program cannot be removed. Removing the recording's audio scene
returns the recording to the one on program.

**Listen** on an audio scene's strip plays it to an audio output, from the
`capture` feature's build: the system default, or the one picked from the tag
on the strip while it plays, which the studio remembers for you rather than
in the scene file. Use headphones: a microphone that hears the speakers feeds
its audio scene back into itself.

A source's **delay** holds it back in every audio scene, up to 2 s, so a microphone
lines up with a camera that lags it. A broadcast's picture already follows its
sound, so its delay holds the sound back from its own picture: use it only for
a publisher whose sound leads their picture.

Each audio scene is mixed on the program clock, and each output reads its
audio scene on its own, so an output that falls behind skips ahead in its own
audio rather than holding up the mixing or another output.

A browser source renders a web page, such as an alert box, chat widget, or
animated graphic, at the canvas frame rate (CEF caps it at 60) over a transparent
background, and its sound joins the audio scenes that hold it. Every page shares one
browser profile, kept in `$XDG_DATA_HOME/moq-studio/browser`
(`~/.local/share/moq-studio/browser` by default) on Linux, in
`~/Library/Application Support/moq-studio/browser` on macOS, and in
`%APPDATA%\moq-studio\data\browser` on Windows, rather than
beside the scene file, so cookies and logins, such as an alert service's,
survive a reload and a restart of the studio. They are not encrypted with the
desktop's keyring or keychain, so a locked keyring never holds a page back and
no keychain prompt interrupts one, and anything that can read your home
directory can read them. On Windows they are encrypted for your account, which
your other programs can still undo without a prompt. One studio at a time can
use the profile: a second one's browser sources fail saying so. When you close
a show, the browser has three seconds to save the profile and exit. If it
stalls, Studio stops its processes and the latest changes to cookies or logins
may be lost. Each page renders in a process of its own, so
a page that crashes fails only its own source, with the reason, while the
stream carries on. A crash of the browser itself fails every browser source.
Either shows at once, since the browser's processes dump no core. On Linux and
macOS each page renders in Chromium's sandbox, so a page that exploits a
browser bug still cannot read your files, keys, or stream credentials. Windows
pages use CEF's sandbox bootstrap too, and fail clearly if it cannot start.
The browser requests only what its pages load, never asking Google for
updates, the time, or autofill suggestions on its own, so pages are not
spellchecked, which would need a dictionary from Google. Nor does it run
browser extensions, even ones your distribution installs for every Chromium.
**Reload** in Sources restarts a page, failed or not. A page's dropdown
lists, such as a `<select>`'s, draw over it and take clicks under
**Interact**, but it opens no other windows (`window.open` and new-tab links
do nothing). Copy and Cut there put the page's selected text on the clipboard,
and nothing from a password field. On Linux, except for a page copied on the
GPU through an X display, the text goes as plain text that the page's own copy
handlers cannot change; on macOS and Windows the page copies as it would in a
browser.

On Linux the sandbox needs unprivileged user namespaces, and a studio run by
a user other than root. Where either is missing, browser sources fail saying
so rather than render a page unsandboxed. Ubuntu refuses them, since
23.10, to any program an AppArmor profile does not allow; as root, allow the
studio, naming the `moq-studio` you run:

```bash
cat >/etc/apparmor.d/moq-studio <<'EOF'
abi <abi/4.0>,
include <tunables/global>

profile moq-studio /path/to/moq-studio flags=(unconfined) {
  userns,
}
EOF
apparmor_parser -r /etc/apparmor.d/moq-studio
```

A text source is a title, lower third, or other plain text the studio draws
itself, on every platform, in the bundled Noto Sans SemiBold, so it looks the
same on every machine. Its words, font size, and color, and a background behind
them with its padding and rounding, are set in the inspector, and show as you
type, on air too. Its picture is as large as its text, so its layers grow and
shrink with it, from their top left corner, rather than stretching. Lines break
only where you break them.

The font covers Latin, Greek, and Cyrillic. Studio refuses unsupported
characters, non-whitespace controls, and text over 4096 glyphs after accent
composition or 4096 pixels on a side. Overlapping glyphs also have to fit
within 4096 × 4096 pixels of total bitmap work. A refused edit leaves the
current text on screen. For anything richer, such as other scripts, fonts, or
animation, use a browser source, which only a build with `cef` has: the macOS
packages, but not yet the Flatpak or the Windows installer. A text publishes no track of its own, so
viewers see it only in the program.

### Media files

A `media` source plays a video or audio file, such as an intro video or a music
bed, on the program clock, and its sound joins the audio scenes like any other
source's. It reads MP4, regular or fragmented, MKV or WebM, MPEG-TS, and FLV, as
moq's importers do, and fails to start on a codec this machine cannot decode.
Studio rejects AVIF and HEIC images dropped as video. Use PNG or JPEG for stills.
A video turned by its file, as a phone held upright records it, plays unturned.
Studio reads about two seconds ahead and rereads the file on each loop or
restart. Keep the file available and unchanged while it plays. MP4 also keeps
an index of sample locations and times in memory. The packet cache targets
64 MiB per play. Studio reports an error if an MP4 sample exceeds 32 MiB or
if it needs over 64 MiB of packets and metadata to start playback.

```toml
[sources.intro]
kind = "media"
path = "intro.mkv"   # relative to the scene file, like an image's
restart = true       # play from the start each time it goes on program

[sources.music]
kind = "media"
path = "music.webm"
loop = true          # start over at the end
```

Without `loop`, it plays once, then holds its last picture, silent, and reads
as ended on its layer and in the inspector and, while the program shows or
plays it, in Health.
**Play** in the inspector plays it from its start again, as does going on program
with `restart`, in a scene on air or always on top, when it was not on program
before. Either clears its picture at once, so the end of the last play never
shows on program. **Stop** in the inspector stops it at once: blank, silent, sound
already queued included, and reading as ended until played again. A file that
cannot be read or decoded fails, with the reason.
Its pictures and sound each have a track of their own (see [Source
tracks](#source-tracks)), used apart as a camera's and a microphone's are: the
pictures while a scene on air shows it, the sound while the audio scene on
program plays it, and either while read. So a music bed that no scene shows
encodes its sound alone. A file with no sound has no strip on the MIX page.

### System audio

A `system_audio` source, **System audio** under Add's **Microphone**, captures
what your other programs play, such as a game, a call, or music. It leaves
out what the studio plays itself, so listening to an audio scene that holds
it does not feed back.

macOS asks for Screen Recording first. Windows needs WASAPI process loopback;
a version without it fails the source, with the reason.

On Linux it needs PipeWire running, and a build with `pipewire`, as the Flatpak
is. A build without `pipewire` does not offer it. A show that has one opens
all the same, and the source fails, saying that it needs PipeWire. There:

- It hears playback on every output, before the output's own volume, mute, and
  effects, so turning down or muting your speakers changes nothing your stream
  hears. A program's own volume still counts.
- Flatpak and Snap apps are heard like any other program.
- Programs the studio started are left out with it, and in its Flatpak,
  every copy of the studio.
- Playback whose program cannot be identified, such as a PulseAudio client on
  another machine, is left out, with a warning in the log. In the studio's
  Flatpak, that is every PulseAudio program outside a sandbox, such as a browser
  your distribution installed. To capture one, build the studio from source
  or use the program's Flatpak or Snap.
- Virtual devices that pass sound along, and JACK programs that both record and
  play, are left out.

### Picked displays and windows

On Linux with the `pipewire` feature, a `picked_display` or `picked_window`
source opens the desktop's screen-sharing picker (xdg-desktop-portal) the
first time it opens, and shows whichever display or window you choose there.
It is the way to share a screen or window on a Wayland desktop, where the
studio cannot list them itself. On a Wayland desktop, Add's **Screen** and
**Window**, and the quick start's Screen, add one, named **Screen** or
**Window**, instead of listing this machine's screens and windows; each adds
a source of its own, with its own grant. The quick start's **Screen** works
even while **Camera** is still looking for devices.

The scene file records only that the source is picked, not what you picked,
so it stays portable. What you picked is the portal's grant, kept per machine
in `$XDG_STATE_HOME/moq-studio/portal.toml` (`~/.local/state` by default),
readable by you alone, under the scene file's path and the source's name. So
the source reopens without the picker, across restarts, on a desktop that
keeps grants. **Rename show** moves the show's own grants with it. New shows
and exported copies start without grants, even at a path used before.
The picker opens again on another machine, after you move the file outside
Studio or rename the source, or if the desktop refuses the grant. Stopping
sharing from the desktop revokes the grant. Cancelling the picker or stopping
sharing fails the source until **Reload** in the inspector asks again.
Cut away first if the
last picture should leave program. It stays on air until a new picture
arrives, even while the picker is open. Removing a source forgets its
grant. Studios open at once share the file safely.

## Guests

Switch on **Guest rooms** on the [MODS](#mods) page first. A show that
already has a room switches it on as it opens. Guests join the studio's
room on its relay from a web page. Their camera and screen appear as
broadcast sources, and the page plays the show back to them without their
own voice. The room follows
[`@moq/room`](https://github.com/moq-dev/moq/tree/main/js/room): a guest
named `alice` publishes `alice/camera.hang` and `alice/screen.hang` under it.
Guests need a relay that verifies tokens, so run your own with
[`moq auth serve`](https://doc.moq.dev/bin/cli) behind it, and a key that can
sign only for the room. The relay must be built from moq's `main` and accept
moq-lite-07 (`--listen-version moq-lite-07`, beside the versions your
other clients use), the version that renews a guest's token without
reconnecting. The join page offers nothing else, so a guest cannot join
through a relay without it.

```bash
moq auth generate --algorithm ES256 --out room.jwk --public-dir keys \
    --root show/guests --publish '' --subscribe ''
moq-studio show.toml --connect 'https://relay.example.com/show?jwt=...' \
    --room guests --room-key room.jwk --join-page https://join.example.com/join/
```

Settings, Guests, sets the room, its key, the join page, and how long a link
lasts, and keeps them in the show's [destinations](#destinations) file as
`room`, `room_key`, `join_page`, and `guest_expiry`. It refuses a room guests
could not join, saying why, before it saves. Like every pane, it saves as you
change it. A saved room is joined at once
off air; on air, the guests already in the old room stay until the stream
ends, and the new room is joined then. The guest flags set the room for one
run instead, and the pane shows a field a flag sets as the flag's. Studio
checks the join page URL, link lifetime, and key file readability supplied
on the command line before opening a window. If the resulting room fails to
load, the show still opens and Studio's Add says why under Guest.
**Generate key** creates a scoped ES256 key in Studio's private app storage.
The **Relay setup** block shows its public key and the relay's required
`--listen-version moq-lite-07` setting. A guest can use **Check camera & mic**
on the join page to choose devices and preview them before joining. The page
also shows **Waiting for host…** until the return feed has video.

- `--room` is a path under the relay's URL, here `show/guests` on the
  relay. The studio's own token must let it subscribe there. A guest's browser
  dials the same relay, so it must be `https://`, or `http://` only to
  this machine or the local network.
- `--room-key` signs each guest's token. The studio refuses a key whose scope
  reaches outside the room, so a stolen key cannot sign for the rest of the
  relay. Put its public half in the directory `moq auth serve --key-dir` reads.
- `--join-page` defaults to `https://join.studio.moq.dev/`. On this host,
  valid guest links at the root redirect to `/join/` with the fragment intact.
  Producer links stay at `/`, which is reserved for the producer console.
  To self-host, run `bun run --cwd js/studio build`, serve all of
  `js/studio/dist` with directory indexes enabled, and set `--join-page` to
  the full URL ending in `/join/`. Update any custom URL that served the old
  guest page at the root. Camera access requires HTTPS or localhost.
- `--guest-expiry` (default `4h`, at least `1m`) is how long a link works,
  and each token the studio renews it with. While a guest is in the room, the
  studio signs them a fresh token every half of it, over a session of its own
  in the room that the room key signs for, and the join page presents it
  without reconnecting. A guest's token may read only their own renewals and
  return feed, at `.renew/<name>/<generation>` and `.return/<name>/<generation>`
  in the room, and the program at `.program`, but anything else the relay lets
  subscribe there can read every guest's, so grant that only to the studio.
  A guest who leaves needs an unexpired link or renewed token to come back.
  Studio's Add says, under Guest, when renewal is failing. Guests see
  renewal and return feed errors until they recover or leave.
- **Upgrading from a studio without renewal:** generate a new room key, drop
  the old one's public half from `--key-dir`, then restart the relay (or wait
  out the old links' `--guest-expiry`) before starting the upgraded studio.
  Links from before let their holder subscribe to the whole room, renewals
  included, so they must die with the old key, and a relay keeps a session
  it already admitted until its token expires.
- With a failover relay, a link still names only the first relay: the join
  page dials one relay, and a guest's token is rooted at the room there, so
  guests drop while that relay is down. The studio follows the room through
  both relays, like any broadcast source, so a guest the failover routes at
  the same path, as a relay in the same cluster does, keeps reaching it.
  Anyone the failover lets publish in the room joins as a guest, so guard the
  room there as on the first relay.

**Invite**, under Guest in Studio's Add, makes a link for one guest name and shows it as
a QR code; **Copy link** puts it on the clipboard instead. The guest's token is
in the link's fragment, which the browser never sends to a server, and lets
them publish only under their own name, so they cannot appear as someone else,
and read only their own renewals, their return feed, and the program.
Treat the link like a password: anyone holding it can join as that guest
before it expires, and is then renewed for as long as they stay, until you
remove them. A guest's broadcasts become sources named after them (`alice`,
`alice screen`) when they first appear, in no scene or audio scene: place
them from Studio's Add and send them to the audio scene on program on MIX
to put them on air. That includes a
guest invited before a restart whose link still works. A guest's source is
saved to the scene file but is not your edit: it stays out of History, so undo
never removes it and a guest joining never loses what you could redo. A guest
who reconnects after you removed their source comes back under a new name
(`alice 2`), since undoing the removal brings back the old one.
**Remove from scenes** is your edit, so it undoes: it takes a guest and their
sources out of every scene and the top layer, and mutes them. A signed token cannot be taken back, so it also stops
renewing theirs and ends their return feed, and they are disconnected within
`--guest-expiry`. That
holds across a restart, whichever scene file you open: removed guests are kept beside the room key, as
`room.guests.toml` for `room.jwk`, so its directory must be writable. Undo puts them back in the scenes but not on
renewal; **New link** lets them back in and renews them again, under a new
generation, so a link from before the removal cannot read their renewals.

While a guest is in the room, the join page plays their return feed: the
program's video, and the audio scene on program without that guest's microphone (a
mix-minus), so they follow the show without hearing themselves back. Ask
guests to wear headphones, so the show does not reach their microphone. The
studio publishes it over its session in the room, never with its own
credentials: the program once at `.program`, and each guest's feed at
`.return/<name>/<generation>`. The video is the program's own two sizes,
and a guest's player picks one for their link; this session uploads the size
a guest watches a second time, and a guest watching the half size makes it
encode as any viewer does. Each guest in the room costs one 64 kbps Opus
encode of their mix-minus. A guest's
screen share stays in their feed, since only their camera's microphone is
taken out.

## Scene file

The collection is TOML, so it diffs and reviews like code. It names devices,
files, and broadcast paths, never a relay URL or token. Check its image paths
and device IDs before sharing it, since they can name your home directory or
hardware. A file from another format version fails to load rather than being
guessed at.

```toml
version = 1

[canvas]
width = 1920
height = 1080
framerate = 30

[transition]
kind = "slide"       # fade, slide, or wipe
duration = "300ms"
direction = "left"  # slide and wipe: left, right, up, or down

[sources.camera]
kind = "camera"

[sources.logo]
kind = "image"
path = "logo.png" # relative to the scene file

[sources.guest]
kind = "broadcast"
path = "room/guest"

[sources.alerts]
kind = "browser"
url = "https://example.com/alerts"
width = 800 # the page's own size, whatever its layers stretch it to
height = 600

[sources.name]
kind = "text"
text = "Ada Lovelace" # all it needs; "\n" breaks a line
size = 48 # the font size, 48 pixels by default
color = "#ffffff" # white by default
background = "#1e3a8acc" # none by default
padding = 24 # around the text, none by default
radius = 12 # the background's corners, square by default

[sources.music]
kind = "media"
path = "music.webm"
loop = true

[audio.guest]
gain = 0.5
pan = -0.5
delay = "80ms"

[sources.main-view]
kind = "scene"
scene = "Main" # draws the Main scene as one picture

[video.camera]
crop = { left = 0.1, right = 0.1 } # trim 10% of the picture off each side
filters = [
    { kind = "chroma_key", color = "#00ff00", similarity = 0.4, smoothness = 0.08, spill = 0.1 },
]

[[scenes]]
name = "Main"
items = [
    { source = "camera", rect = { x = 0, y = 0, width = 1920, height = 1080 }, locked = true },
    { source = "guest", rect = { x = 1280, y = 720, width = 640, height = 360 }, shape = { corners = [0.12, 0.12, 0.12, 0.12], border = 4 }, filters = [{ kind = "drop_shadow", x = 8, y = 8, blur = 12, color = "#00000080" }] },
    { source = "logo", rect = { x = 0, y = 0, width = 1920, height = 1080 }, filters = [{ kind = "opacity", amount = 0.3 }] },
]

[[scenes]]
name = "Break"
items = [
    { source = "camera", rect = { x = 0, y = 0, width = 1920, height = 1080 } },
]

[[scenes]]
name = "Game"
items = [
    # Its place in the portrait picture, while the show goes out in both.
    { source = "game", rect = { x = 0, y = 0, width = 1920, height = 1080 }, portrait = { rect = { x = 0, y = 0, width = 1080, height = 1152 }, crop = { left = 0.2, right = 0.2 } } },
    { source = "logo", rect = { x = 1600, y = 40, width = 280, height = 120 }, format = "landscape" }, # shown only in landscape
]

[[scenes]]
name = "Recording"
recorded = true  # recordings hold this scene rather than the program
items = [
    { source = "logo", rect = { x = 780, y = 40, width = 280, height = 120 } },
]

[[audio_scenes]]
name = "Voices"
sounds = ["guest"]

[[audio_scenes]]
name = "Stream"
program = true # the audio scene the broadcast carries
scenes = ["Voices"]

[[audio_scenes]]
name = "Headphones"
recorded = true # recordings hold it rather than the one on program
scenes = ["Voices"]
sounds = ["music"]

[[top]]
source = "logo"
rect = { x = 1600, y = 40, width = 280, height = 120 }
```

Source kinds are `camera`, `display`, and `microphone` (each with an optional
`id`, the default device without one), `window` (with an `id`),
`picked_display` and `picked_window` (no fields; see
[Picked displays and windows](#picked-displays-and-windows)), `system_audio`
(no fields; see [System audio](#system-audio)), `image` (PNG or JPEG), `media` (a video or audio file; see
[Media files](#media-files)), `color` (`#rrggbb` or `#rrggbbaa`),
`broadcast`, `browser` (a `url`, and a `width` and `height` up to 4096),
`text` (its `text`, and optionally a `size`, `color`, `background`, `padding`, and
`radius`), and `scene` (with the `scene` it draws). Studio's Add fills in ids.

Studio refuses to open an older scene file containing `kind = "replay"` and
reports the unknown source kind. It leaves the file untouched. Remove that
source and the layers and audio references that use it before reopening the show.

All scenes share the show's canvas and frame rate.
Set `recorded = true` on at most one scene to record that scene instead of the
program. `safe = true` marks the scene the panic key cuts to, on one scene at
most, which must be able to go on program.

`[[audio_scenes]]` lists the audio scenes, in the order MIX lists
them, each with its `name`, the sources whose `sounds` it holds, and the other
audio `scenes` it holds. Exactly one is on `program = true`, and
`recorded = true` has recordings hold one rather than the one on program.
Without `[[audio_scenes]]`, the collection has one audio scene, `Program`, on
program and holding nothing. `[audio.<source>]` sets a source's linear `gain`,
`muted` (which the strip's mute and the panic key set), `pan` (`-1.0` hard left to `1.0` hard right, centered by
default), and `delay`, in every audio scene holding it. Its optional `filters`
array applies only to microphone and system-audio sources, in this order:
`{ kind = "suppress" }`, `gate` with `open_db`, `close_db`, `attack`, `hold`,
and `release`, `compressor` with `threshold_db`, `ratio`, `attack`, `release`,
and `makeup_db`, `limiter` with `threshold_db` and `release`, or `duck` with
`under`, `threshold_db`, `depth_db`, `attack`, and `release`. Durations use
strings such as `"25ms"`; `under` names another microphone or system-audio
source. Filters run before bus gain and mute, so a muted ducking source can
still trigger another source, and the source's own encoded track carries the
filtered sound too. Guest, broadcast, media, and browser sound stays unfiltered.

Studio still reads and writes version 1. If a show uses a removed field or
kind, Studio names it when opening the file. To update an older show, edit a
copy while Studio is closed.

- Remove `blend` and `keyframes` from layers. Set the desired static position,
  crop and filters directly on each layer.
- Remove `lut`, `mask` and `luma_key` filters and any `lut` sources.
- Replace a `move` or `stinger` transition with a `fade` and its `duration`.
  A duration of `"0ms"` cuts immediately.
- A `clone` shared the picture but had its own crop and filters. Before
  redirecting any layers, move the original's crop and filters from
  `[video.<original>]` to each layer that used the original. Do the same
  for each clone and its layers. Put the source filters first. Apply the
  layer's crop to what the source crop leaves, including in any portrait
  placement. For example, trimming 10% from the left twice trims 19% in all.
  Clear the original's crop and filters, then point the clone layers at
  the original and delete the clones.
- Replace a `program` source with a named `scene` that does not draw itself,
  or remove it and its layers.
- Whenever you delete a source, delete its `[video.<source>]` table too,
  even if it's empty.

Older shows with `[published.<source>]` tables or scene `published`, `size`, or
`audio` fields fail to load. Remove those tables and fields, then adjust any
layers that used a different canvas. Use **Both at once** for portrait and
landscape renditions of the program.

`portrait = true`, a top-level key, sends a portrait picture beside the
landscape one (see [Both formats at once](#both-formats-at-once)). Meanwhile,
in a scene or `[[top]]`, a layer's `format`, `landscape`
or `portrait`, shows it only in that picture, both without one, and its
`portrait`, a `rect` and `crop`, places it in the portrait picture, where it
sits on the landscape canvas, fitted to the turned one, without one. A layer
shown only in landscape takes no `portrait` place.

Each entry of a scene's `items` is one of its layers, back to front, and each
`[[top]]` an always-on-top layer: the `source` it shows and its `rect` on the
canvas, in pixels, and optionally `visible = false`, `locked = true`, which
the picture's pointer passes through, and its `crop`, `filters`, and `shape`.

A layer's `shape` cuts it to an outline, before its filters, so a drop shadow
follows it: `corners`, how round each corner is (top-left, top-right,
bottom-right, then bottom-left) as a fraction of the layer's shorter side,
from 0, square, to 0.5, and a `border` that many canvas pixels wide inside the
outline, white unless its `color` says otherwise.

`[video.<source>]` sets a source's `crop` and `filters` wherever it is shown.
Each layer can also set its own `crop` and `filters`.

A `crop` trims a fraction
(0 to 1) of the picture off its `left`, `top`, `right`, and `bottom`, opposite
sides together trimming less than the whole, and stretches the rest over the
layer. A layer's crop trims what its source's crop leaves. Scaling and blur
keep trimmed pixels out of the picture's edges. Filters apply in order,
the source's then the layer's, with lengths in
canvas pixels:

| Filter | Settings |
| --- | --- |
| `opacity`, `grayscale`, `sepia`, `invert` | `amount`, 0 to 1, as in CSS |
| `brightness`, `contrast`, `saturate` | `amount`, 0 or more, 1 leaving the picture as it is, as in CSS |
| `hue_rotate` | `degrees`, as in CSS |
| `blur` | `radius`, the standard deviation; the edges fade out, as in CSS |
| `drop_shadow` | `x`, `y`, `blur` (the standard deviation), and `color`, as in CSS |
| `chroma_key` | `color` keyed out, and `similarity`, `smoothness`, and `spill` from 0 to 1 |


The studio writes the file a second after the last change, so a burst such as a
slider drag is one write, and once more on quit. Edits that never pause for a
second are written five seconds after the first, so a crash loses at most the
last five seconds of edits. Each write replaces the whole file at once, never
leaving half of it, and a collection that has not changed is not rewritten, so
a hand-written file keeps its comments and layout until the next edit in the
studio. A failed write shows over the page and
is retried every second; until one succeeds, a crash loses every edit since the
last write.

Edit the file by hand only while the show is closed. Studio reads it once, as
the show opens, and never writes over a change made outside it since: before
each write it checks that the file still holds what it last read or wrote, and
if not, it leaves the file alone and says it changed outside the studio. Until
that is settled nothing you edit in the window is saved. To keep the file's
version, quit and open the show again. To keep the window's, save it with
**Export show copy…**, or move the changed file aside, and Studio writes its
own in its place within a second. A file deleted while the show is open is
written again at the next edit, or on quit. One overwrite remains possible: a change saved in the instant between
the studio's last check and its write replacing the file.

Undo reaches back through the last 100 edits since the show opened, and is
forgotten when it closes. A `show.history.toml` beside a show, from a studio
that saved them, is neither read nor written, and can be deleted. It may hold
sources since removed from the show, so check it before sharing the folder.

## Output

The program publishes as two H.264 renditions, at the canvas size and at half
of it, at the canvas frame rate, with the audio scene on program as Opus stereo audio,
under the broadcast's path, while on air. A canvas under 360 lines has no
half size. Studio averages pixels in linear light for the half-size picture
so fine details like thin text and borders keep their brightness.
A show going out in both formats adds its portrait picture's renditions to the
program's broadcast, at the canvas turned and half of it, beside the
landscape ones and sharing their audio. The catalog ranks them below the
landscape ones (`preference` -1): a player with a screen first keeps the
renditions shaped like it, and one without, such as a recorder or a restream,
takes landscape. GO LIVE's checks time the encoder and size the connection for both.
Timestamps come from the studio's own clock, so a source that stalls repeats
its last picture instead of holding up the stream. If the audio clock jumps
by more than 200 ms, for example when the computer wakes, Studio
leaves a gap in the stream and recording so audio resumes in sync with video.

Each rendition follows its share of the lowest bandwidth estimate among the
relay connections serving it: a closing uplink lowers its bitrate at once, and
an opening one raises it back over a few seconds, up to 0.07 bits per pixel
(about 4.4 Mb/s for 1080p at 30 fps). The half size is funded first. When
the share left for
the canvas size cannot fund it over the half size, the catalog lists it as
disabled and viewers move to the half size until the uplink recovers. A viewer
joining a track whose newest group has grown heavy asks for a keyframe, and
the encoder cuts one, so later viewers start near it.

A new canvas size or frame rate, from Settings or an undo,
takes effect live. A track never changes what it carries, so the old
renditions' tracks end and new ones are listed in their place in a catalog
update, on the same timeline, and viewers switch to them; the video pauses
while the new encoders open. Items keep their place in canvas pixels. A canvas
the encoder cannot take stops the video, saying why, until the canvas changes
again. Going live with one fails, saying why.

The canvas size encodes whether or not anyone watches, so a viewer who arrives
late can fetch the recent past. The half size encodes only while someone
watches it. On demand copies and encodes the canvas size only while someone
watches it too, which saves that work but leaves nothing from before the first
viewer; audio encodes either way. A recording has an encoder of its own (see
Recording). A hardware encoder that reads
the GPU (NVENC on Linux, VideoToolbox on macOS, Media Foundation on Windows)
takes each frame there when it can read the GPU the studio draws on. When it
cannot, such as NVENC while the studio draws on a laptop's integrated GPU, the
studio passes over it for an encoder that reads each frame back to the CPU
(the opt-in `vaapi` or `openh264` features), which the Health window counts.
Frames the encoder cannot keep up with are dropped rather than delaying the
stream.

### Source tracks

Studio keeps a local track for each camera, display, window, image, media
file, color, microphone, and system audio source. The local catalog lists them
by name under `live.kixel.studio`'s `sources`, each as a hang catalog on the
program's clock. Only the program goes to the relay.

Showing or hearing a source on program costs no extra encode session. With
**Each source too**, a recording subscribes to the source's own tracks.
Only while subscribed, captured video and media files encode their pictures
as H.264, before filters. A display or window with a
still picture restarts its capture to supply the first frame. A change in
size or color space moves the picture to a new track. Images and colors
keep one picture, the image file or a one-pixel PNG. A browser or text
source has no track of its own. A broadcast source already has its publisher's
tracks.

A microphone, system audio, or media file encodes its sound as Opus while
the recording reads it, before gain, mute, and delay. A lost buffer or a
break between subscriptions leaves a gap. Opus runs on the CPU and uses no
video encode session.

The Health window counts open video encode sessions. Hardware limits vary
by GPU.

| Encoder | Sessions |
|---|---|
| The program's canvas size | 1 while on air |
| Its half size | 1 while someone watches it |
| The portrait picture's, while the show goes out in both | as the program's |
| The recording at canvas size | 1 while recording |
| Each camera, display, window or media file with video | 1 while its own video track is being recorded |

For example, a live landscape show with a camera, a display, and a window
uses one session at canvas size. A viewer watching the half size adds one.
Recording the program adds another, bringing the total to three. With
**Each source too**, recording all three sources brings it to six.

If the GPU refuses a source encoder, the source keeps drawing and its layer
reports the track failure. Going live leaves recording sessions in place,
so it can fail if no encoder is available. When the program uses hardware,
sources also use hardware, except with Vulkan Video, which takes the
program's external GPU images. With Vulkan Video or a software program
encoder, sources use hardware when available and software otherwise.

### Recording

The record button in the title bar, on any page, saves the program or the
scene picked in Settings, Recording at the show's canvas size
to `<show> <UTC start time> [<recording ID>].mp4` in the `--recordings` directory,
live or not. The recording has an encoder of its own, opened only while it
records, at full quality whatever the uplink grants the live stream, as OBS's
advanced output mode records apart from streaming. It costs one more encode
session and one more copy of each program frame while recording. With
**Each source too** in Settings, Recording, every camera, display, window,
media file, microphone, and system audio source records into a file beside it,
`<show> <UTC start time> [<recording ID>] [<source>].mp4`, holding the capture before
any filter, or the sound before its gain and mute; a source being recorded
encodes whether or not it is on program.
Each broadcast source, a guest's included, records its broadcast as it arrives
from the relay, the largest video its publisher ranks highest (a show going
out in both formats records its main one) and its audio copied without a
re-encode, on
its publisher's timestamps, into a file named after it while it is live. A
guest who leaves finishes their file, and one who joins again goes on in a new
one, numbered after the first, since each join is a new broadcast with a
timeline of its own. A source added while recording
starts its file then, and one removed finishes its file then. A new canvas
size or frame rate, or a capture that
changes size or color space, moves the video to a new track, so the recording
or that source goes on in a new file,
numbered after the first, since players show only one video track. Every
segment and source file carries the same recording ID, and each new start
gets its own ID even within the same second. Studio shortens long show and
source names and includes a fingerprint so names with the same prefix stay
distinct in the recordings folder. A new recording
starts at the live edge, at the first group that covers the moment it opened,
so it starts at most one group early rather than with the seconds before it,
and a file that goes on from another, after its tracks were replaced, starts
up to 2 s back, so a track that goes on, such as the program audio, repeats up
to 2 s of the last rather than losing what was published while it finished. A
file that falls 2 s behind, such as on a stalled disk, skips what it missed. The
program and local sources are read from the studio's own broadcasts, never what
the relay serves, so a recording starts and stops without touching the live
stream. The audio scene it holds is
encoded a second time for it while recording: the one on program, so the file
holds what viewers hear, or the one Settings, Recording picks, which viewers never
can. Off air, only the
recording's encoder encodes the program.

Each file plays while it grows, so a crash leaves a playable fragmented MP4,
and becomes a regular MP4 when the recording stops or the studio quits.
Quitting first lets the recording's encoders publish what they still hold, and
the program's file keeps it. A file nothing reached before the recording
stopped is removed. If a file failed, the Health window shows its name
and the reason until the next recording.

While a file is written, a sidecar `<name>.mp4.unfinished` sits beside it. A
crash, a power loss, or a write that failed leaves the sidecar, and the next
launch repairs that file without asking: it writes `<name>.repaired.mp4`
beside it, numbered if a file already has that name, a regular MP4 of
everything the file holds up to its last complete fragment, leaves the
original untouched, and removes the sidecar, so the file is repaired
only once. The repair runs in the background. Its result appears in the
Health window and in the log. Studio leaves files that another studio is
still recording alone.

### Source frames

Sources make the opposite trip. A frame already on the GPU is drawn where it
lies: PipeWire camera and VA-API decode DMA-BUFs on Linux, given a Vulkan
driver that imports them, and NV12 capture and VideoToolbox decode surfaces on
macOS. A browser source's page is copied on the GPU from the shared texture CEF
paints, given the same Vulkan DMA-BUF import and a display to paint through:
the Wayland one when `$WAYLAND_DISPLAY` is set and has an output, such as a
monitor, needing no XWayland, or else
the X one in `$DISPLAY`, when the X server runs on the studio's GPU, since
CEF paints on the X server's there. On macOS it is copied from the IOSurface
CEF paints, through Metal, and on Windows from the D3D11 texture CEF paints on
the studio's GPU, through Direct3D 12. Studio alternates between two textures
per page and returns the shared surface to CEF when the GPU finishes copying.
The compositor draws an open popup over its page. Every other source, every source on a
GPU that cannot import, and every still image delivers its frames from the
CPU, which the compositor uploads. On Linux a browser source takes that path
with no display at all too, and there renders its page in software, WebGL
included, so a WebGL page runs slower. Software paints share memory with the
studio, which uploads only the changed rectangles after the first paint.

## Hotkeys

Settings, Hotkeys binds a key to the **Panic** key,
starting or stopping a recording, **Go live**,
**End stream**, each scene, which its key takes, as its pad does, and each
sound, which its key mutes or unmutes, as its strip's button does. The [command palette](#command-palette)
lists the same actions with their keys. Press **Bind**, then the key with any
modifiers, including **Super** on Linux, **Win** on Windows or **Cmd** on macOS.
Escape or leaving the window or tab cancels. Every action starts unbound, so
no key a game uses is taken unasked, and a key bound to one action is refused for another
until it is cleared there. Recording uses the choices in Settings, Recording.

The key pressed is the key that fires, wherever it sits, on any keyboard layout
and after a layout change: the tab names it as the layout printed it when it
was bound. Keypad keys bind apart from the keys above the letters, so keypad 1
and 1 can do different things; the tab calls them **Keypad 1** and **1**.

Bound keys fire even while another app, such as a game in full screen, has
focus, and the app does not see them, so bind keys you do not type or play
with, such as a function key, a keypad key, or one with modifiers:

- **macOS** and **Windows** register them with the system, which needs no
  permission. A key another app already registered is refused, saying so, as
  is a key the system has no name for. On macOS 15 and later, the system
  refuses a key whose only modifiers are Option, or Option and Shift. Windows
  hears a keypad key only with NumLock on, cannot tell keypad Enter from Enter
  so refuses it, and fires a binding on Enter for both.
- **Linux on X11** grabs them from the X server by where they sit, so any key
  binds, such as ö on a German layout or a key with no name, and fires
  whatever NumLock and CapsLock are.
- **Linux on Wayland**, where no app hears keys meant for another, asks the
  desktop through its GlobalShortcuts portal (KDE Plasma, and GNOME 48 and
  later). The desktop shows its own dialog, may bind other keys than those
  asked, and lists them in its shortcut settings; the tab shows what it
  bound. Without the portal, or if the dialog is declined, bound keys work only
  while the studio has focus, and the tab says so.

The bindings, the snap and grid settings, and the output **Listen** plays on
are kept per user in the app's settings, `~/Library/Application
Support/moq-studio` on macOS, `$XDG_DATA_HOME/moq-studio` (or
`~/.local/share/moq-studio`) on Linux, and `%APPDATA%\moq-studio\data` on
Windows, apart from the scene file, so a scene file moves between machines
without one operator's keys. A key bound to a scene follows it when renamed in
the studio.

## A picture that stalls

When a camera or broadcast stops sending pictures, Studio repeats the last
one. After one second it marks the layer in amber on the canvas and on
each scene pad that shows it. The row shows how long the picture has been
frozen, for example **No new picture for 3 s**. The health dot counts
stalled pictures on the program, even off air, and in recorded scenes.

Click the layer's badge and choose **Open it again** for a camera or
**Subscribe again** for a broadcast. If the picture stays frozen, check the
camera cable and close any other app using it, or ask the sender to check
their connection. A window or display can stay still without sending a new
picture, so Studio skips this check for both.

## Health

Click the health dot to see the most urgent problem, each destination's
connection state, the round trip to the first connected relay, the bitrate
sent to it, packet loss, and the encoder in use. Open **Details** for the
full report. Studio grades the local stream once a second using the thresholds
in moq's `hang::health`.

If one relay fails while another serves, the stream is degraded. If none
serve, it is unhealthy. Health also warns when an encoder drops frames or
stops, the compositor fails to draw the canvas, a source on air stalls or
fails, a file ends, or the studio has to upload a browser source from
memory. A warning names the affected program or recorded scene.

- **Relays** lists each connection and its negotiated protocol.
- **Uplink** shows estimated capacity, packets lost, and the percentage of
  sent bytes lost. **Sent to relay** includes overhead and retransmissions.
  **Media written** counts the program's video and audio, even
  when the relay pulls only some tracks. Studio grades loss while the relay
  pulls video. The capacity estimate alone cannot tell you how much room
  is left on the link.
- **Tracks** shows each program track's bandwidth grant, bitrate, and frame
  rate. While someone watches a picture, Health names any rendition the
  uplink has turned off or the only remaining size if its grant falls below
  the encoder's minimum. It waits a full second to confirm the shortfall
  and holds off while the initial grant climbs.
- **Sources** groups local tracks by source. They do not count toward the
  outgoing media rate. Still images and colors carry no media to grade.
- **Encoders** shows open sessions, frame counts, timings, and drops.

## Virtual camera

The **Virtual camera** toggle in Settings, Destinations, shows the program as a
camera that video-call and conferencing apps can pick, at the canvas size and
frame rate. The camera stays on until you turn it off or quit. Studio copies
frames only while an app reads the camera. Changing the canvas size or frame
rate reopens the camera, so the app must open it again. Studio hides the
camera in Add while it is on to prevent a feedback loop.

PipeWire and macOS label the program as full-range sRGB with BT.709 primaries.
The Linux loopback device uses limited-range I420 with BT.601 through 576
lines and BT.709 above that; v4l2loopback before 0.13 drops that label, so
apps may show slightly different colors. The sent count includes each picture once when
Studio hands it to the system camera. A full queue or a newer picture
replacing an unread one counts as a drop.

- **Linux** offers a PipeWire camera named "kixel.live Studio" when PipeWire
  support is installed. Without PipeWire, Studio writes to the first
  [v4l2loopback](https://github.com/v4l2loopback/v4l2loopback) device that
  accepts the canvas size, for apps that open `/dev/video*` directly.
  Loading the module needs root. To create one device, run
  `sudo modprobe v4l2loopback devices=1 exclusive_caps=1 card_label="kixel.live Studio"`.
- **Flatpak** cannot access a kernel loopback device. It uses PipeWire for the
  virtual camera and reports that requirement if PipeWire is unavailable.
- **macOS:** a camera extension the app carries. The first time you turn a
  camera on, macOS asks you to allow it in System Settings > General > Login
  Items & Extensions > Camera Extensions, which needs the app in
  Applications; then turn the camera off and on again. From then on apps list
  "kixel.live Studio" even while Studio is closed, when it shows nothing. A
  newer app replaces the extension the first time you turn the camera on
  after updating. Only the app feeds the extension, so Studio run from a
  build outside the app has no virtual camera.
- **Windows:** virtual camera output is not available yet.

## Driving the studio

`moq-studio --control <socket> show.toml` opens the studio as usual and also
listens on a Unix socket at that path, so a script or an AI agent can see the
window and use it as you would. The control socket isn't supported on Windows,
so there the studio refuses `--control`, `--headless`, and `ctl`. The socket is yours alone: the studio makes
it readable and writable only by you, answers only processes running as you,
refuses a path where another file or a running studio already is, and removes
the socket when it exits. It never listens on the network, and without
`--control` it does not listen at all. Add `--headless` to run the studio
with no window, drawing off-screen on the GPU at 1440x900, for CI or a
machine with no display. Without a scene file, it opens the latest show in
the app's storage, or a new one, as a first launch would; it neither reads
nor changes the window's recent shows, so name the scene file to be sure
which show it opens. Its clipboard text is its own: what it copies, it
pastes, and the desktop's clipboard text is neither read nor replaced.

`moq-studio ctl --socket <socket> <command>` sends one command and prints the
answer:

- `snapshot` prints the window's accessibility tree, each widget with its
  name, role, value, and bounds, and the studio's state: the page, the
  program, the selection, each source's status, and the whole show.
- `screenshot <file.png>` saves what the window shows.
- `click`, `right-click`, `double-click`, and `hover` act on a target, and
  `drag <from> <to>` presses on one and lets go on another.
- `scroll <target> --dy <points>` scrolls what is under it, down for a
  positive `dy`, and `--dx` sideways.
- `type <text>` types into the focused field, and `key <combo>` presses a
  key, such as `Enter`, `Escape`, or `ctrl+z`, as the keyboard would: a
  bound hotkey fires, Settings > Hotkeys binds it, and `ctrl+c`, `ctrl+x`,
  and `ctrl+v` copy, cut, and paste.
- `wait` blocks until `--shown <target>` is in the window, `--gone <target>`
  is not, `--settled` (every source started and drawing), or
  `--state '<JSON pointer>=<JSON>'`, such as `--state
  '/studio/page="Mix"'`, failing after `--timeout` (10s by default).
- `quit` closes the studio, as its Close button does.

A target is a widget's name as `snapshot` lists it, such as `"Add a layer"`
or `"tone fader"`; `contains:<text>` for a name holding the text; `id:<n>`
for a node ID from the same layout; or `at:<x>,<y>` for a point in logical
pixels. A click that matches no widget, several, or a disabled one fails and
says so, and a widget scrolled out of view is scrolled in first. A minimized window draws
nothing to act on, so every command but `quit` fails until it shows again.
For example:

```bash
moq-studio --headless --control studio.sock show.toml &
moq-studio ctl --socket studio.sock click "Add a layer"
moq-studio ctl --socket studio.sock wait --settled
moq-studio ctl --socket studio.sock screenshot add.png
moq-studio ctl --socket studio.sock quit
```

To watch the real window's frame times with no display, run it under
`WLR_BACKENDS=headless sway`; the dev shell has `sway`, and `grim` for its
screenshots.

## Development

Install [Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md) on `PATH` for local checks.
Use the Nix dev shell (`direnv allow`, or `nix develop --command ...`) so
tooling matches CI. On a Linux host that is not NixOS and has an AMD or Intel
GPU, the shell also points Vulkan, VA-API, GBM, and EGL at its own Mesa (and
Intel's `iHD`), since the host's drivers cannot load from a Nix binary; an
NVIDIA host keeps its own driver, and a `VK_DRIVER_FILES`,
`LIBVA_DRIVERS_PATH`, `GBM_BACKENDS_PATH`, or
`__EGL_VENDOR_LIBRARY_FILENAMES` you set wins. Then:

```bash
just check   # Lint everything, including the quest tree
just test    # Run the tests, under Clippy for the full-feature Rust build
just ci      # Both, as CI runs them
just fix     # Auto-fix formatting
just join    # Serve the web app locally, with guest invites at /join/
just shots   # Render views of the window to PNG in target/shots
```

Windows has no Nix, so there `just check-rust` and `just test-rust` run the
Rust half of `just check` and `just test` natively, from Git Bash, given the
Ninja `cef` needs. The browser sources' own tests need a GPU, and either
Developer Mode or an elevated shell to make symbolic links, so run them apart.
They start the studio build as their helper. On Windows the build also stages
`moq_browser_helper.exe` and its DLL beside `moq-studio.exe`, so the tests use
the companion bootstrap automatically:

```bash
cargo build -p moq-studio --features cef
MOQ_STUDIO_BIN=$PWD/target/debug/moq-studio.exe \
  cargo nextest run -p moq-scene --features cef --run-ignored only -E 'binary(browser)'
```

`just shots studio audio` renders only the views named, each a test in
`rs/moq-studio/src/shots.rs` that draws one state of the window, the studio
views on `rs/moq-studio/shots/show.toml` and `first_launch` on a new show. They draw on Mesa's software Vulkan driver, so need no display or GPU, and
run on Linux only, where that driver builds. `SHOTS_DIR` picks another output
directory; a full run clears old PNGs only from the default one.

`rs/moq-scene` is the UI-free compositor, `rs/moq-studio` the app,
`rs/moq-studio-camera` the macOS virtual camera's extension,
`rs/moq-studio-v4l2` the Linux v4l2loopback backend, and
`js/studio` the producer and guest web app, built on `@moq/room`, `@moq/publish`, and
`@moq/watch`. Like the
Rust crates, those come from the `moq` submodule rather than npm, so
`bun install` needs it checked out, and Nix to build `@moq/libav`. See
[AGENTS.md](AGENTS.md) and [CONTRIBUTING.md](CONTRIBUTING.md), and the
[quest tree](quest/README.md) for planned work.

Releases run the [release checks](.github/workflows/release-checks.yml) on the
commit being shipped. See [Cutting a release](CONTRIBUTING.md#cutting-a-release)
for the dispatch and asset checks.

## License

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

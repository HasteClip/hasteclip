# The in-game overlay

To see what just happened without leaving the game: with *Settings → App →
In-game overlay* on, <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>Tab</kbd> opens
it with the last seconds of the replay buffer, on a timeline. The game and the
recording go on meanwhile.

## What it does

- **What just happened.** The last 15 seconds, paused at their end. What was
  before comes when the timeline's scrolled there, as far back as HasteClip
  keeps. It goes from HasteClip's memory straight to the overlay's: nothing is
  written to the drive until something is saved or cut out. While recording,
  the end of the recording's file is copied out instead.
- **Cut out** a part of it, or of any clip, with each track's level set. A cut
  is encoded anew, which a game would feel, so it waits until the game's
  closed; without a game it's made at once, at a low priority.
- **The bar**: save the last 15 or 30 seconds, 1 or 2 minutes or all of it,
  record, mark, screenshot, stream.
- **The library**, by day and game, with kills and markers on the timeline.
- **Scenes, sources, presets and sounds.**
- **Ten languages**: Windows' own, or picked in the bar. The texts are English
  in the code and in `lang/*.json` for the others; a test checks that every
  language has every text. The translations haven't been checked by native
  speakers.

It's left out of recordings, and nothing is loaded into the game. So it can't
be seen over a game that's exclusively fullscreen: borderless works.

## How it works

It's in `hasteclip.exe`, which starts itself again with `--overlay`: a process
of its own, looked after by `overlay::Overlay` in the app. It draws with
OpenGL, which gives a see-through window, and if anything goes wrong in it,
the recording doesn't notice. It talks to HasteClip as any other app does
(see [docs/control.md](../../docs/control.md)); the last seconds come through
`look_back`. What it logs is in HasteClip's log.

## Platforms

Windows only (`overlay::OFFERED`): the switch isn't there elsewhere. What the
others would need:

- `look_back` hands the seconds over in Windows shared memory
  (`crates/capture/src/held.rs`), behind `capture::LOOK_BACK`. macOS and Linux
  have shared memory too, but it isn't written.
- The window itself (over the game, no focus stolen, left out of recordings)
  and the shortcut are Windows' (`src/win.rs`). On Linux, Wayland has no way
  for an app to put its own window over another without layer-shell.

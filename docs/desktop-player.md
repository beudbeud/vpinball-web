# Desktop player

`vpw-desktop` builds `vpinball`, an executable that plays a table in a native
window. There is no browser or web view in it: the same engine draws through
Vulkan, with sound through ALSA and input from the window system.

## Build

```sh
sudo apt install libasound2-dev libudev-dev   # Debian and Ubuntu
cargo build --release --locked -p vpw-desktop
./target/release/vpinball path/to/table.vpx
```

Visual Pinball's script library and the room's environment map are embedded,
so the executable can be copied anywhere on its own.

## Files

ROM archives keep their set name, such as `mm_109c.zip`. They are looked up in
the `--rom` location, in `roms/` next to the table, next to the table, in
`~/.local/share/vpinball-web/roms` and in `~/.pinmame/roms`.

| Path | Content |
| --- | --- |
| `~/.config/vpinball-web/settings.json` | Preferences, launch options, keyboard and gamepad bindings |
| `<table>.settings.json` next to the table | What that table needs different |
| `~/.local/share/vpinball-web/nvram/` | Each machine's settings and high scores |
| `~/.local/share/vpinball-web/values/` | Values saved by table scripts |
| `~/.cache/vpinball-web/light/` | Traced light, rebuilt when missing |
| `~/.cache/vpinball-web/pictures/` | Textures ready for the GPU, rebuilt when missing, up to 4 GB |

The XDG environment variables move these folders. State is saved when the game
is paused and when it ends.

## Settings for every table and for one

`settings.json` in `~/.config/vpinball-web` applies to every table. A file next
to the table, `My Table.settings.json` for `My Table.vpx`, goes over it and only
needs what differs:

```json
{
  "volume": 0.5,
  "camera": "front",
  "keys": { "plunger": "Enter" },
  "graphics": { "bloom": false },
  "launch": { "backglass": 1, "maxTexture": 2048 }
}
```

The command line goes over both and is not saved. A change made in the menu is
saved in the table's file if there is one, and in `settings.json` otherwise.
Bindings and the performance monitor stay with `settings.json` unless the
table's file names them.

The button at the top of Settings in the pause menu says which: "For all tables"
starts a file for this table, and "For this table" sets that file aside, as
`My Table.settings.json.bak`.

The pause menu leads to all of them, under Settings, Graphics and Audio. Keys,
buttons, volumes, the camera and the graphics change at once; the Startup page,
which holds `launch`, is for the next start. It only shows `rom`, and steps
through screen numbers but not window areas: write those in the file.

`launch` holds the options of the command line:

| Entry | Value |
| --- | --- |
| `fullscreen` | `true` or `false` |
| `rotate` | `0`, `90`, `180` or `270` |
| `screen` | The playfield's screen number |
| `backglass`, `dmd` | `false`, `true` for an ordinary window, a screen number, or an area such as `"1024x256+1920+800"` |
| `profile` | `"auto"`, `"standard"` or `"raspberry-pi"`; `graphics` in the same file adjusts it |
| `maxTexture` | Pixels, 2048 or more |
| `compressTextures` | `true` or `false`; without it, the profile decides |
| `mipmaps` | `true` or `false`, for smaller copies of the textures; without it, the profile decides |
| `pup` | `false` leaves out the video of a PuP pack |
| `grill` | `false` leaves the speaker panel out of the backglass |
| `rom` | An archive or a folder, relative to the table |

`null` leaves an option at its default. Entries that make no sense are reported
when the player starts, and ignored.

## Memory and loading time

The first start of a table decodes its textures and stores them; later starts
only read them. Textures are held to 4096 pixels a side, or 2048 on a computer
with less than 6 GB of memory; one that is long and narrow, such as a playfield,
keeps up to twice that length. `--max-texture <pixels>` chooses another size:
smaller saves memory, larger keeps the detail of 8192-pixel light maps.

Medieval Madness (VPW 1.0.1, 427 MB) takes about this much on a laptop with
integrated graphics, counting the memory of the GPU:

| `--max-texture` | First start | Later starts | Peak memory |
| --- | --- | --- | --- |
| 4096 | 15 s | 8 s | 2.4 GB |
| 2048 | 14 s | 8 s | 2.5 GB, then 1.9 GB |

`--compress-textures` holds the textures compressed, as BC on a PC and as ETC2 on
a Raspberry Pi, whose profile does so by itself. Light maps brighter than white
stay as they are, since a Raspberry Pi reads no compressed format for them.
`--mipmaps` adds smaller copies for what is drawn small. GPU memory in use on
Medieval Madness at `--max-texture 2048`, on the same laptop:

| Textures | GPU memory |
| --- | --- |
| Neither | 1135 MB before GPU memory was reserved in smaller pieces |
| Compressed, memory reserved in smaller pieces | 549 to 585 MB |
| Compressed with mipmaps, likewise | about 680 MB |

None of these changed the frame time there. What they change on a Raspberry Pi,
whose memory is much slower, is still to be measured.

## Raspberry Pi

On a Raspberry Pi the player starts with lighter settings: no
multisampling, bloom, shadows, traced light, ambient occlusion or live
reflections, compressed textures with mipmaps, and late frames shown at once where the display allows it. They
follow the Raspberry Pi profile Recalbox uses for Visual Pinball. Settings
changed in the menu are kept. `--profile raspberry-pi` tries them on another
computer and `--profile standard` turns them off.

The profile also turns on the flat renderer: the fixed parts of the table are
photographed once, with one layer per lamp, and only what moves is drawn live.
The photographs are multisampled, which smooths the table at no cost while it is
played, and what moves over them has its edges smoothed on the way to the
screen. They are taken while the loading screen is up, and again after a change
of view, when the picture stands still meanwhile: about five seconds for the 125
lamps of Daft Punk on a Raspberry Pi 5. The resolution stays at 100 %; `"adaptive": true`
lets slow frames lower it. A `"flat": false` in `settings.json` or in the
table's file goes over it.

Moving parts that keep still are photographed as well, and lamps that burn
steadily are added to the photograph of the table, until something changes.
The layers of light a baked table brings are photographed too, one picture per
lamp, except on parts a script can move.

Measured on a Raspberry Pi 5 with 4 GB at 1920x1080 on Daft Punk: 60 frames a
second, also on an upright screen (`--view cabinet --rotate 270`) with a ball in
play.

## Without a desktop

When neither `DISPLAY` nor `WAYLAND_DISPLAY` is set, as on Recalbox, the player
takes the whole screen through DRM and reads keyboards and gamepads from the
kernel. It needs Vulkan, access to `/dev/dri` and `/dev/input`, and no other
program holding the screen. It uses the screen's preferred mode; `--screen` and
`--list-screens` choose among the connected ones. There is no mouse, and the
DMD and backglass windows are left out.

## Measuring performance

`RUST_LOG=warn,vpinball=debug` prints one line a second, averaged over that
second for the processor and sampled for the GPU: game (physics, script and
ROM), sync (copying the game to the renderer), draw, the wait for the display
and the time of each GPU pass. Laptops on battery run much slower.

## Controls

The defaults are those of the browser player. Bindings are written as W3C key
codes, which name the physical position of a key: `KeyZ` is the key labelled W
on an AZERTY keyboard. `Escape` opens the pause menu, `C` changes the view and
`F` or `F11` toggles full screen.

The keyboard and gamepads work at the same time. On a gamepad the shoulder
buttons are the flippers, the bottom face button the plunger, the directional
pad nudges, Select inserts a coin, Start starts a game and the guide button
opens the pause menu; holding it and pressing Start quits.

## Several screens

```sh
vpinball --list-screens
vpinball --fullscreen --screen 0 --backglass=1 --dmd=1024x256+1920+800 table.vpx
```

`--dmd` shows the machine's score display, dot matrix or segments. On a table
without a ROM that writes its score with flashers beside the playfield, as many
original tables do, it shows those, and so does every other place for the score.
`--backglass` shows the artwork of a `.directb2s` file with the table's name,
or the table's own picture. The machine lights its
lamps, and the score is shown in its speaker panel, or over the bottom of a
picture without one, unless `--dmd` gives it a window. With either window open,
the playfield's window leaves the score and the backglass out. The same artwork dresses the machine's head when
the table does not model one, and the score is shown in the display window of
its speaker panel when it has one. Without a value, each opens an ordinary
window. Wayland compositors ignore window coordinates, so use screen numbers
there.

`--no-grill` leaves the speaker panel out of the artwork of a `.directb2s` file,
wherever the backglass is shown: beside the playfield, in its own window or on
the machine's head. The score goes below the artwork, and is as wide as it in
the first two.

### PuP packs

The video a PuP pack keeps running on the backglass plays in the backglass
window, or on the machine's own backglass without that window. It replaces the
artwork of a `.directb2s` file. A pack is a folder named after the game, which is
`cGameName` in the table's script, inside a `pupvideos` or `PuP` folder next to
the table, or in `~/.local/share/vpinball-web/pupvideos`.

The video is decoded by `ffmpeg`, which has to be installed, in a process of its
own. That takes a good part of one processor core: `--no-pup` leaves it out.

## Speed

`RUST_LOG=info,vpinball=debug` prints one line a second with the time spent by
the processor and by the GPU. Three things are done differently from the web
player to keep both low:

- A DCS sound board (Williams and Bally tables of 1994 and later that this port
  knows) runs on a thread of its own. Its sound comes 20 ms later.
- The table's fixed geometry fills the depth buffer before it is lit, so hidden
  pixels cost next to nothing. The picture is the same.
- The Raspberry Pi profile uses the flat renderer, without multisampling, reflections, bloom or ambient occlusion.

What remains on a baked table is mostly its light layers, one per lit lamp.

## Upright screens

A cabinet has a monitor on its side in place of the playfield. This shows the
table alone and fills that monitor with it:

```sh
vpinball --fullscreen --view cabinet --rotate 270 --backglass=1 table.vpx
```

- `--view cabinet` uses the inclination, field of view and layback the author
  stored for cabinets. It then stretches the picture so the near edge of the
  playfield touches the bottom and both sides of the screen. The author's own
  scale and offsets are not used. On a screen of quite another shape the table
  keeps its proportions.
- `--rotate` turns the playfield window clockwise, menus and pointer included.
  Leave it out when the system already turns the screen. The backglass and DMD
  windows are never turned.
- The score leaves the playfield as soon as a backglass or DMD window is open.
  Without one, a small score stays in a corner.
- There is no pause button in this view; `Escape` opens the menu.
- `C` leaves this view for the usual three and does not come back to it. Start
  the player with `--view cabinet` again.

The same in a settings file: `{"camera": "cabinet", "launch": {"rotate": 270}}`.

## Not supported

- OpenGL: the graphics driver has to provide Vulkan.
- The animations and score reels of `.directb2s` files, beyond the lamps an
  opening animation leaves lit, and the lamps only a
  table script switches.
- PuP videos that follow events of the game, their sound, and the screens of a
  PuP pack other than the backglass. FlexDMD.
- Physical dot matrix displays, and force feedback through DOF.
- A table library: the table is chosen on the command line.
- Rebinding from the menu: edit `settings.json` instead.

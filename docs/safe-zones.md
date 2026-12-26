# How to write a safe zone file

**Safe zones** show where a video player's own interface covers your picture: a bar at the top, a column of
buttons, the name and caption at the bottom. FilmCraft draws them over the Program and Source monitors so you
can frame your picture around them. They are a viewer aid only: they are never in an exported file, an
exported frame or a rendered frame, and they are not saved in the project.

Turn them on with **View ▸ Safe Zones ▸ Show Safe Zones**, or in a monitor's wrench menu under **Safe Zones**.

FilmCraft comes with one layout, **Vertical Short Video**. Its numbers are our own round numbers. They are
approximate: no player shows exactly these areas. For the player you publish to, write your own file with
numbers you measured, for example from a screenshot of your own phone.

A safe zone file is data only: one text file. It cannot hold a script or a program, it cannot reach the
internet or your files, and nothing in it is used as a file name or an address.

## Where it goes

One file per layout, with a name that ends in `.json`, in the `Safe Zones` folder inside FilmCraft's data
folder (the command `safeZones.list` names the folder):

```
Safe Zones/
  How to write a safe zone file.md
  my-layout.json
```

FilmCraft reads the folder when it starts and when you run **View ▸ Safe Zones ▸ Reload Safe Zone Files**.
A file with a mistake is left out, and `safeZones.list` gives the reason; the other files keep working.
Folders inside `Safe Zones` are not read, and links are not followed.

## A small layout

```json
{
  "schema": 1,
  "id": "me.my-layout",
  "name": "My Layout",
  "aspect": [9, 16],
  "note": "Measured from my own phone. Approximate.",
  "free": { "x": 0.1, "y": 0.12, "w": 0.7, "h": 0.5 },
  "shapes": [
    { "type": "rect", "x": 0, "y": 0, "w": 1, "h": 0.12, "label": "Top bar" },
    { "type": "rect", "x": 0, "y": 0.62, "w": 0.8, "h": 0.38, "label": "Name and caption" },
    { "type": "roundRect", "x": 0.8, "y": 0.4, "w": 0.2, "h": 0.6, "radius": 0.02, "label": "Buttons" },
    { "type": "circle", "cx": 0.9, "cy": 0.5, "r": 0.04, "fill": false },
    { "type": "line", "x1": 0, "y1": 0.99, "x2": 1, "y2": 0.99, "label": "Progress bar" }
  ]
}
```

| Key | Meaning |
|---|---|
| `schema` | Always `1`. |
| `id` | Your own short id: 1 to 64 letters, digits, dots, dashes, underscores. It cannot start with `filmcraft.`. Two files cannot share one: the first in name order keeps it. |
| `name` | Shown in the menus and read by screen readers. 1 to 80 characters. |
| `aspect` | The picture shape the layout is made for: two whole numbers from 1 to 20000, width then height. `[9, 16]` and `[1080, 1920]` mean the same. |
| `note` | Optional text for the reader of the file, up to 2000 characters. |
| `free` | The area that stays free: `x`, `y`, `w`, `h`. Drawn as an outline with the label "Free area". |
| `shapes` | The areas the player covers. Up to 200. |

## Numbers

Every number is a share of the frame, from 0 to 1. `x`, `w`, `cx`, `x1`, `x2`, `r` and `radius` are shares of
the frame **width**; `y`, `h`, `cy`, `y1` and `y2` are shares of the frame **height**. `x` 0 is the left edge
and `y` 0 is the top edge. To turn a measurement in pixels into a share, divide it by the frame width or height:
240 pixels from the top of a 1920 pixel high frame is `240 ÷ 1920 = 0.125`.

## Shapes

| `type` | Keys | Drawn as |
|---|---|---|
| `rect` | `x`, `y`, `w`, `h` | a box |
| `roundRect` | `x`, `y`, `w`, `h`, `radius` | a box with round corners |
| `circle` | `cx`, `cy`, `r` | a circle around the point `cx`, `cy`. It is round on screen: `r` is a share of the width |
| `line` | `x1`, `y1`, `x2`, `y2` | a line between two points |

Every shape can also have:

- `label`: a short text drawn in the shape and read by screen readers, up to 40 characters. Leave it out for
  no label. A label is not drawn when its shape is too small to hold it, or when it would cover a label
  drawn before it ("Free area" comes first, then the shapes in file order); screen readers still read it.
  The label of a `line` stands above the line; near the top of the picture it stands below it, and near a
  side it moves in, so it stays inside the picture.
- `fill`: `true` (the default) fills the area, `false` draws only its outline. A line has no `fill`.
- `source`: where the numbers come from, up to 500 characters. It is for you and other readers of the file;
  it is not drawn. `free` can have a `source` too.

Where two filled shapes overlap, the fill looks darker.

## What is refused

A file is left out, with its reason, when:

- it is larger than 64 KB, is not valid JSON, or is not a plain file (a link or a folder);
- it has a key this page does not name;
- a number is missing, is not a number, or is outside 0 to 1;
- a shape or the free area reaches outside the frame;
- a width, height or radius is 0 or less, or a line has two equal ends;
- a text is too long, or has hidden or control characters; the name is empty;
- the `id` is not as described above, or an earlier file already has it.

At most 100 files are read; the list says when more were left out.

## When nothing is drawn

- The layout is made for another picture shape than the monitor shows (for example a 9:16 layout over a 16:9
  sequence). A stretched layout would give wrong positions, so nothing is drawn and a note in the picture says so.
- The chosen layout is gone (its file was deleted). A note says so; choose another layout.
- The monitor shows no picture.

## Without the window

| Command | Result |
|---|---|
| `safeZones.list` | the folder, every layout (id, name, aspect, number of shapes, free area, note) and every refused file with its reason |
| `safeZones.reload` | reads the folder again, then the same list |

The switches and the choice are preferences: `guides.safeZone.program`, `guides.safeZone.source` (on or off
for each monitor), `guides.safeZone.layout` (the id) and `guides.safeZone.strength` (how strong the fill is,
10 to 100). Read them with `prefs.get` and set them with `prefs.set`. Without the window nothing is saved: a value
set there lasts only for that session. To keep it, set it in the running app. The app and the command need the
same token, 64 hex characters in `FILMCRAFT_CONTROL_TOKEN`, so start both from one shell:

```sh
export FILMCRAFT_CONTROL_TOKEN="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
filmcraft --control 9886 &
```

Once the window is open, in the same shell:

```sh
filmcraft-cli --bridge 127.0.0.1:9886 exec prefs.set key=guides.safeZone.program value=true
```

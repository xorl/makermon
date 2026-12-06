# MakerMon logo

An **M** whose middle stroke ends in a printer nozzle, which lays down a heartbeat line: you make things, MakerMon watches them. It's monochrome, in the greys of [Vesper](https://github.com/raunofreiberg/vesper) (MIT), the public theme MakerMon uses as its default. The `MAKERMON█` cursor comes from the app header.

| File | Use |
|---|---|
| `makermon-icon.svg` | Main app icon (1024×1024, rounded tile with padding). Source for `src-tauri/icons`. |
| `makermon-icon-small.svg` | 16–64 px version (full-bleed tile, heavier strokes). Used for the favicon, `32x32.png`, the small Windows tiles and the 16–48 px frames inside `icon.ico`. |
| `makermon-mark-mono.svg` | Single colour, no tile. Uses `currentColor`, for stickers, laser engraving, menu-bar templates and dark or light backgrounds. |
| `makermon-wordmark.svg` | Icon + `MAKERMON█` in light text, transparent background, for dark backgrounds. |
| `makermon-wordmark-light.svg` | The same with dark text, for light backgrounds. The README switches between the two with `<picture>`. |
| `makermon-social.svg` | 1280×640 banner (GitHub social preview, site hero, Open Graph image). Its cursor is Vesper mint, the only colour in the set. |
| `png/` | Rendered PNGs of the above. |

The wordmark and banner set their text in the system monospace font (Cascadia Mono, Consolas, Menlo…) like the app does, so the SVGs can look slightly different from one machine to the next. For print or anything that has to look the same everywhere, use the PNGs or convert the text to outlines in Inkscape (Path → Object to Path).

## Colours

| | Hex |
|---|---|
| Mark, light text | `#EDEDED` |
| Tile top / bottom | `#1C1C1C` / `#101010` |
| Tile edge | `#282828` |
| Dark text (light backgrounds) | `#101010` |
| Dim text | `#A0A0A0`, `#505050` |
| Accent, used sparingly (Vesper mint / orange) | `#99FFE4` / `#FFC799` |

Leave clear space around the icon of at least ¼ of its width. Don't recolour the tile, stretch the mark, or put the light mark straight onto a busy background: use the tile, or the mono mark in one colour.

## Regenerating the app icons

```sh
npx tauri icon branding/makermon-icon.svg          # writes src-tauri/icons (delete the android/ and ios/ folders it adds)
npx tauri icon branding/makermon-icon-small.svg -o /tmp/small
cp /tmp/small/{32x32,Square30x30Logo,Square44x44Logo}.png src-tauri/icons/
cp branding/makermon-icon-small.svg static/favicon.svg
```

Then rebuild `icon.ico` so it uses the small artwork for 16/24/32/48 px and the main artwork for 64/128/256 px. Any ICO tool will do; Pillow does it in a few lines with `save(..., sizes=..., append_images=...)`.

## Licence

The logo is released under the same MIT licence as the rest of MakerMon. Use it, change it, or put it on a sticker. Just don't use it in a way that suggests someone else's project is the official MakerMon.

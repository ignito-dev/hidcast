# HIDCast icon

The SVGs are the sources; everything else is rendered from them.

| File | What it is | Used by |
| --- | --- | --- |
| `hidcast-icon.svg` | App icon on the macOS icon grid (824 px body in a 1024 canvas) | `png/`, `HIDCast.ico`, `HIDCast.icns` |
| `hidcast-ios.svg` | The same artwork full-bleed and opaque (iOS rounds the corners) | `ios/HIDCast/Assets.xcassets/AppIcon.appiconset` |
| `hidcast-mark.svg` | Logomark without the tile; the keycap is `currentColor` | The app's empty state, when no receiver is connected (`gui/assets.rs`) |
| `social-preview.svg` | 1280×640 card for GitHub (Settings → General → Social preview) | `social-preview.png` |

Rasters were rendered with resvg (the renderer GPUI uses): `png/hidcast-<n>.png` at 16–1024 px,
`HIDCast.ico` with 16/24/32/48/64 px BMP entries and a 256 px PNG entry, `HIDCast.icns` with PNG
entries from 16 to 1024 px, and the iOS icon as a 1024 px RGB PNG with no alpha channel.

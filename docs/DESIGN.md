# Iron design (Mac), 24/11/26

Ali's ask: "Design it after safari." This file is the look we build to. It learns Safari's patterns.
It copies no Safari code, icons or images. All icons are our own simple SVG strokes.

Status: measured 24/11/26 from a screenshot of Ali's Safari (macOS 26, dark mode, one tab, 1324x940
window). craft-anything's runtime_ui_read stayed blocked by its "Ask before running" switch, so the
numbers come from pixel scans of that screenshot. Sizes still marked (check) were not visible
(light mode, tab bar with 2+ tabs).

## Measured (points)
- Toolbar band: 52 tall. Controls 36 tall, 8 from the top. No hairline under the toolbar.
- Controls are grouped in pill capsules (radius 18): fill = window color plus about 8% white,
  a 1px darker outline, a faint inner highlight. Same fill for the address field.
- Left: traffic lights, then a capsule at x 96 (62 wide: sidebar icon plus a small chevron),
  9 gap, then Back | Forward in one capsule (72 wide) with a thin divider between them.
- Address field: a pill 542 wide, centered on the window (x 390 to 933 in a 1324 window, about 41%).
  Magnifier icon 12 in from the left, placeholder "Search or enter website name" in secondary text.
- Right: one capsule 110 wide (three 36 buttons: share, new tab, tab overview), 8 from the edge.
- Dark window color sampled: rgb(56,48,56) (tinted by the wallpaper); capsule rgb(76,66,76);
  outline rgb(38,32,38); icons rgb(138,135,138) when disabled.
- With one tab Safari shows no tab bar at all. The tab bar appears with 2 or more tabs.
- Window corners are large (about 26) and drawn by macOS.

## Principles
- The page is the star. Chrome is thin, quiet and the same color as the window.
- Follow the system: light and dark mode, system font, accent color, reduced transparency.
- One row of controls. Text buttons become icons with tooltips (`title`) and aria labels.
- Nothing loose: popovers and menus sit in soft rounded boxes with a shadow (Ali's taste refs:
  MacApps/taste/ui/next-episode-card).
- Errors and notices are quiet: one line, no red boxes unless data is at risk.

## Layout (Brave's format, Safari's style)
```
+--------------------------------------------------------------------------------+
| o o o  [ Tab one    x ][ Tab two ][ Tab three ] (+)                                |  tab strip 38
+--------------------------------------------------------------------------------+
| ([<|>]) (r)   ([shield]    example.com    [star])              ([sidebar][dl]) |  toolbar 44
+--------------------------------------------------------------------------------+
| page                                                                            |
```
- Row 1 is the tab strip. It shares the title bar with the traffic lights (78px free at the left).
  Always shown, even with one tab. Tabs are up to 220 wide (min 90), 30 tall. The new-tab button
  sits right after the last tab. The empty strip drags the window.
- Row 2 is the toolbar, 44 tall. Left: Back|Forward capsule, then Reload. Middle: the address
  pill (32 tall, fills the room, max 720), shield inside on the left, star inside on the right.
  Right: one capsule with Sidebar and Downloads.
- Window: title hidden, title bar transparent (Tauri `TitleBarStyle::Overlay`, `hidden_title(true)`).
- The strip and toolbar are drag areas (`data-tauri-drag-region`), except their controls.
- Active tab: a raised rounded box (radius 8). Inactive tabs are flat with a hover fill.
  No hairlines except a faint one under the toolbar. Each tab: favicon slot (16), title, close
  button on hover and on the active tab.
- Sidebar (hidden by default, toggled by the button and Cmd+Shift+L): 240px, holds Bookmarks,
  History and Downloads with a segmented switch at the top. It slides in. When open, the page
  moves right (Rust gets the new left inset).
- Page area: the tab webview, from the bottom of the toolbar to the window edge.
- Shield menu: a native macOS menu (Rust, `shield_menu`), so it floats over the page.
- Motion: 150 ms ease-out. Hover fills, tab grow and shrink, active tab fade, popover fade and
  scale from 0.98, sidebar slide, focus ring. Off with prefers-reduced-motion.
- Tabs send a Safari user agent on Mac, so Google and YouTube serve their current pages.

## Address field
- Height 32, full pill radius 16, fills the toolbar between the side groups (max 720).
- Not editing: shows only the host (`example.com`), centered, secondary color for nothing else.
  A small lock glyph is not shown: http pages show "Not Secure" in secondary text before the host.
- Editing (focus): shows the full URL left aligned, all text selected, accent focus ring.
- Placeholder: "Search or enter website name".
- Left inside the field: shield button (native blocking mode menu). Right inside: bookmark star. Reload sits left of the field.
- Tabs shared with Claude: a 3 px `--accent` line under the tab chip and a 3 px `--accent` frame around the page (Phase 3 step 3). No new token.
- A thin accent-colored load bar runs along the bottom of the field while a page loads.
- Suggestions: a rounded popover under the field, same width, rows 36px with title in primary
  and URL in secondary, a small kind icon (tab, bookmark, history) instead of the uppercase word.
- Bookmark star: inside the field on hover/editing, right side.

## Color tokens (CSS custom properties, light / dark)
| Token | Light | Dark |
|---|---|---|
| --win (toolbar, tab bar) | #ececec (check) | #322e33 (Safari sampled rgb(56,48,56), tinted) |
| --tab-active | #ffffff | #3d3d40 |
| --field (capsules, address) | rgba(0,0,0,.05) | rgba(255,255,255,.08) |
| --capsule-line | rgba(0,0,0,.10) | rgba(0,0,0,.35) |
| --field-focus | #ffffff | #1e1e1e |
| --text | rgba(0,0,0,.85) | rgba(255,255,255,.85) |
| --text-2 | rgba(0,0,0,.5) | rgba(255,255,255,.55) |
| --hairline | rgba(0,0,0,.12) | rgba(255,255,255,.1) |
| --hover | rgba(0,0,0,.06) | rgba(255,255,255,.08) |
| --accent | AccentColor (CSS system color), fallback #0a84ff |
| --danger | #d70015 | #ff453a |
| --popover | #ffffff, shadow 0 8px 24px rgba(0,0,0,.18) | #2c2c2e, shadow 0 8px 24px rgba(0,0,0,.5) |
Dark values switch with `@media (prefers-color-scheme: dark)`.

## Type
- `-apple-system` (SF Pro), 13px for controls and tab titles, 12px secondary, 11px captions.
- Tab titles weight 400, active tab 500. No uppercase labels anywhere.

## Controls
- Toolbar icon buttons: 36x36 inside capsules, icon 16 to 18 stroke 1.5, no border of their own, hover fill
  --hover, pressed a bit darker, disabled 35% opacity.
- Icons (own SVG): sidebar (rect with a left divider), chevron left/right, reload arc, plus,
  down-arrow into tray (downloads), shield, star, x.
- Menus and popovers: radius 10, padding 4, rows 28 with radius 6 highlight in accent at 15%.

## Other screens
- Error page: centered, 15px title, 13px secondary text, one plain Retry button. Matches theme.
- Restore tabs: a slim bar under the tab bar: "Restore 3 tabs from last time?" with
  Restore and Not now. Dismisses itself after choice.
- Video stuck bar (step 14): same slim bar: "Video stuck?", then two accent text buttons, "Reload without blocking" and "Not now". Shown for the active tab only, under the Restore bar. It pushes the page down like the other slim bars.
- Storage error: same slim bar style with --danger text.
- History, Bookmarks, Downloads: inside the sidebar. Rows 28 to 40, title plus secondary host,
  search field at top (history), Clear button quiet at the bottom.

## Native side
- Window: `TitleBarStyle::Overlay`, hidden title, min size 640x400.
- Rust layout gets two numbers from the chrome: left inset (0 or 240) and top inset
  (tab strip + toolbar + any bar), replacing the fixed SIDEBAR and TOPBAR constants.
- Window vibrancy is not used yet: it needs a transparent window and the private API flag.
  Solid system-like colors first; vibrancy is a later option.

## Not in this pass
- Compact tab layout (tabs inside the address bar), tab groups, favicons (slot reserved),
  tab overview grid, reader mode, share button.

## Home screen (Ali picked 24/11/26: search, favorites, most visited, recently closed, clock and greeting, background picker)
New tabs and launch open Iron's home screen instead of Google. It is drawn by the chrome webview
(it needs our own data, and a page in a tab never gets IPC); the tab has no page loaded yet.
```
                         9:41 PM
                    Good evening, Ali
          [ (magnifier) Search or enter website name    ]

          Favorites
          [tile][tile][tile][tile][tile][tile][tile][tile]
          Most visited
          [tile][tile][tile][tile][tile][tile][tile][tile]
          Recently closed  (one quiet line per tab, up to 5)
                                                     (bg picker, bottom right)
```
- Background: `public/home/bg-dark.jpg` or `bg-light.jpg` (made by Codex), cover, follows the system
  theme by default. Picker: Auto, Dark, Light, Your photo. A soft scrim keeps text readable.
- Clock: 64px light weight, then the greeting 20px in --text-2 ("Good morning / afternoon / evening",
  with the first name from macOS if it can be read).
- Search field: 44 tall pill, 560 wide, frosted (backdrop blur) over the background. Enter does the
  same as the address bar.
- Tiles: 72x72 soft rounded box (radius 16, frosted, lift shadow on hover) with the site's first
  letter (favicons come later), title under it in 12px, one line. Up to 8 per row, 2 rows max.
- Recently closed: quiet text rows, title primary, host secondary. Click reopens the tab where it was.
- Sections with nothing to show are left out. No empty boxes.
- Motion: content fades up 8px over 250ms on first show; tiles hover-lift 2px.

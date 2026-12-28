# UI notes from AppControl 2.0.0.1088

Observed from the running app on 2026-12-26 (free version, 1920x1080, 100% scaling).
Sources are screenshots and the public manual only. No code was decompiled.
Colors were sampled from JPEG screenshots, so expect an error of a few units per channel.
Sizes are read by eye from 1:1 captures, so treat them as within about 2 px.

Reference images are in `ui-reference/`. They show another company's product and this PC's
app list: use them for local comparison only, and do not ship or publish them.

## Window

- Default size about 853 x 959 px, resizable, custom title bar, rounded corners.
- Title bar: logo and name at the left; settings cog, minimize, maximize and close at the right.
- Content area scrolls between the title bar and a fixed bottom navigation bar.
- Bottom navigation: starts at y 887, about 72 px high, four centered items spaced 104 px apart.
  Each is an icon above a label. The active icon sits in a pill of about 64 x 32 px.
- Maximized: the layout stretches, with no extra columns. Time labels on the graph get denser.
- Font looks like Roboto, about 14 px for rows and 12-13 px for labels.

## Colors

| Role | Light | Dark |
|---|---|---|
| Window background | gradient `#F1EFFD` (top) to `#FAF8FD` | `#121318` |
| Bottom navigation | `#EAE8F5` | `#1F1F29` |
| Active navigation pill | `#D2D2EE` | `#35364A` |
| Accent (active tab) | `#6668DF`, white text | `#9CA0FF`, dark blue text |
| Idle tab | `#E8E7F9` | `#1B1B25` |
| Time period button | `#DFDDF2` | `#2D2E40` |
| Row menu button | `#E2DDF1` | `#2D2C3E` |
| Value pill | `#F3F2F8` | `#171721` |
| Search box | `#E9E7F5` | `#1A1A24` |
| Side panel | `#FDFBFE` | `#1B1B25` |
| Panel card | `#F2F0F5` | `#22222C` |
| Usage tile | `#E1DEE9` | `#2E303C` |
| Panel action button | `#E1E0F2` | `#323347` (disabled `#33333D`) |
| Graph tooltip | `#2F2F39`, light text | `#E2E0EB`, dark text |
| Unread event row | `#F9E8CA` | `#2A251F` |
| Unsigned label | `#F4CF89` | about `#4B3A0C` |
| Event count badge | `#7F94FF` | `#839CFF` |
| New app badge | `#00CD4C` | `#00C753` |
| Return to live button | red (manual picture) | `#FD8A77` |
| Clear All button | `#FFD7D3`, dark red text | dark red |
| Switch, on / off | `#6469DE` / `#767680` | not sampled |

The tooltip is inverted: dark on the light theme, light on the dark theme.

## Monitor screen

Top to bottom, at the default size:

1. **Tabs** (y 62-90): pills with a bold name and a smaller live value, then a round `+`.
   When viewing the past, a pin button and a time button with a double arrow appear at the right.
2. **Graph** (y 105-405): stepped line with rounded corners and a vertical gradient fill.
   The line and fill turn red as the value gets high. The axis has only top and bottom labels,
   on the right. The scale adapts: CPU showed 100%, memory 65%, GPU 30%.
   - Event badges sit above the graph with a thin vertical line. Nearby events merge into a count.
   - No data is a dotted line with a small plug icon.
   - From one hour up, a stretch without data is never wider than 28 px; a longer one becomes a break
     of that width. Recorded time is to scale. `src/ui/axis.rs` says where each time is, for the graph
     and everything over and under it. Pointing at a break says from when to when nothing was recorded.
   - "All" starts at the first value of the measure and device shown. A time without any value says so
     in words.
   - CPU, GPU, Disk and Power have a line of the temperature over the graph, from blue at 40 °C to red at the critical temperature, with its own scale at the left. A click on its value below the graph hides it.
   - Memory shows a used/total bar there instead ("16 GB / 32 GB").
   - Net adds a dotted middle line (68 KB/s) under a much higher top label (19 MB/s), so one spike
     does not flatten the rest.
3. **Time labels** (y 424), sliding with the graph. None in a break and none ahead of now; the first
   after a break says the date again when the day is another.
4. **Time controls** (y 447-480): period button, then a range slider holding a mini graph, with start
   and end times and a framed, draggable window. When zoomed, the period button becomes "Zoom Out".
5. **Search and "Sort by"** (y 513).
6. **App list**: 40 px rows, grouped under Apps, Background Processes and Windows.
   Row: menu button, icon, name, running triangle, process count, publisher in gray, activity icons,
   mini graph, value pill. Higher values get a darker, bolder pill.

Behavior:

- Hover: thin vertical line and a tooltip with date, time, temperature, total, the top 5 apps and
  "Click graph to see N others".
- Click: pins that moment with a colored line with dots at both ends.
- Drag: zooms into the range.
- Time menu: 5 minutes, 3 hours, 1 day, 3 days, 14 days, 30 days.
- Sort menu: current measure, Publisher, App Type, plus the "Hold Ctrl to pause" hint.
- Row menu: Kill, Disable, Block Network, CPU Priority, separator, Events, App Details.

## Side panel (details, event details, settings)

- Slides over the right side: starts at x 353, about 500 px wide, below the title bar and above the
  bottom navigation. The screen behind stays visible.
- Header with icon, title and close button, then a scrolling body of rounded cards.
- App details order: four action buttons, Hardware Usage tiles, About, File Info, path and hash,
  processes per user, detected activities. The GPU tile appears only for some apps.
- Kill and Disable are grayed out for protected apps such as Windows Explorer.
- Event details: time and a sentence, App info card, About card.
- Settings: a start page with a search, what is worth doing first, and six topics that each say how they
  are set now; one topic is open at a time, with a way back in the title. What can be seen is chosen by
  seeing it. Rows: icon, bold title, control at the right, gray description. `src/ui/settings/find.rs`
  says what is in which topic and by which words it is found.

## Apps screen

- Search box, filter pills (Activities, Disabled), and a View menu for expand and collapse.
- One card per publisher with a chevron, menu button and name. Apps are indented under it in 40 px rows.
- Unsigned apps come first. A filled triangle means running, an outlined one means not running.

## Events screen

- Search box, filters (All Events, Apps, Publishers, Unread Only) and "Mark all as read".
- Grouped by day in a card. Row: time, colored type icon, app icon, name, triangle, publisher or an
  Unsigned label, and the event name at the right.
- Unread rows are tinted, with a colored left edge. The navigation icon shows the unread count.

## Measured footprint (the number to beat)

Window open, a few minutes after installation, one reading of each:

| Process | Private working set | CPU over 20 s |
|---|---|---|
| `appcservice` | 44.2 MB | 0.09% |
| `appchelper` | 1.6 MB | 0% |
| `AppControl` | 75.5 MB | 0.02% |
| `AppControl` (second) | 206.9 MB | 2.21% |
| **Total** | **about 328 MB** | **about 2.3%** |

Installed size is 77.7 MB. The UI process grew later: its total working set went from 273 MB to 390 MB
after the screens were browsed. CPU is a share of the whole processor (24 threads).
Its use with the window closed was not measured.

## Not observed

- Disabled, network blocked and CPU priority row states (seen only in the manual pictures).
- The Temp and Battery tabs, which need the paid version.
- Animation timing, and scaling other than this PC's setting.

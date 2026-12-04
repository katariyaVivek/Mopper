# Wireframes (build 2 layout)

Canvas: https://claude.ai/artifact/WWCRvtYTXhXG916qCeExmQ (private to the owner).
Every frame is clickable in Play; the flow map shows how they connect.

## Why the layout changed

On the first real Windows run (1920×1080, full screen) the size column was
pushed off-screen: three drive cards in a wrapping row made the scroll area
wider than the window, and every row stretched to that width. The new
structure removes the cause rather than patching it:

- **Sidebar** (208 px): Overview · Clean up · Explore, plus live scan status.
- **Fixed 96 px size column**, right-aligned, on every list. Names and
  reasons truncate with "…"; sizes never do.
- **Detail panel opens on demand** (420 px) instead of always taking space.
- **One storage bar by category** replaces one card per drive; drives are chips.
- **Docked action bar** whose label is the action: "Free 9.07 GB now · Recycle 200 MB".

## Frames

| # | Frame | Reached from | Goes to |
|---|-------|--------------|---------|
| 7 | First launch, still scanning | Launch | Overview (same screen, filling in) |
| 1 | Overview | Sidebar, Done | Clean up, Explore |
| 2 | Clean up list | Overview, sidebar | Item detail (row), Confirm (action bar) |
| 3 | Item detail | Clean up row, Explore finding | Clean up (close), Explore |
| 4 | Explore | Overview top folders, sidebar, Item detail | Item detail, Clean up |
| 5 | Confirm cleanup (build 2) | Clean up action bar | Done, Clean up (cancel) |
| 6 | Done (build 2) | Confirm | Overview, Clean up (retry skipped) |

## Findings from the first real run to fix

- Electron auto-updater caches (`%LOCALAPPDATA%\<app>-updater`) showed up as
  leftovers. They're installer downloads for apps that *are* installed:
  treat them as caches.
- A bare `electron` folder in Local AppData is a developer cache, not an app.

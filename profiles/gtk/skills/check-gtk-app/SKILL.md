---
name: check-gtk-app
description: Run a GTK app without a screen, control it through Broadway in the browser and take screenshots. Use to check any change to a GTK interface.
---

# Check a GTK app

The box has no screen. Use the cheapest way that answers the question. Prefer the project's own `just` recipes where they exist.

## Behavior: tests

`with-display cargo test` runs tests in a GNOME session of their own, with GNOME's font and colors.

- It draws without a graphics card, so results are the same everywhere. If the box has one and the test needs it, set `GSK_RENDERER=vulkan`, GTK's own default.
- Test what can be said as "after X, the widget or model is in state Y".
- Go through properties, actions and signals. Avoid fixed coordinates.
- Fix the causes of GTK warnings.

## Appearance: screenshots

If the project has a recipe for screenshots, run it under `with-display`, then open the images and look at them. Check light and dark, wide and narrow. Look for cut-off or overlapping text, wrong spacing, missing icons and poor contrast. Images rendered inside the app lack popovers, dialogs and shadows. Use Broadway for those.

## Interaction: Broadway

Broadway shows the app as a web page inside the box.

1. Start it in the background: `run-broadway ./target/debug/app > /tmp/app.log 2>&1 &`
2. Wait until the log says `run-broadway: open http://127.0.0.1:8080/`. `BROADWAY_PORT` changes the port.
3. Open that address as in the skill `use-browser`, and take a screenshot.
4. The page is one canvas without elements. Click by coordinates from the screenshot: `playwright-cli mousemove X Y`, `mousedown`, `mouseup`. Type with `type` and `press`.
5. Take another screenshot to see the result. Stop the app when done.

Small icons look slightly blurred, and Broadway never uses a graphics card. Judge layout and interaction this way, not fine rendering.

## Flatpak

Install runtimes with `flatpak --user`, so that they stay in the home. Build with `flatpak-builder --user --disable-rofiles-fuse`.

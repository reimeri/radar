# Session browser

In an existing session, open **Panels → Browser**. Pin Browser to keep its globe on the right rail. Click the
address, enter an HTTP(S) URL or a development server such as `localhost:5173`,
and press Enter. Back, forward and stop/reload sit to the left of the address;
the driver menu and **⋯** (browser options) sit to its right. Use **×** at
the top of the right rail to hide the panel without closing the tab.
On narrow panels the driver menu shows just the bot or person icon.

Drag the panel divider to resize it up to half the window width. Use **⋯**
to expand directly to that width or restore the previous width. The same menu
lets you find text, change logins, or close the tab. With the page focused,
Ctrl+L selects the address and Ctrl+F replaces it with Find. Press Enter for
the next match; dismiss Find with its × or Escape to restore the address.
Right-click selected page text to **Copy**, **Find in page**, or **Quote in
prompt**. Quoting appends a Markdown quote to your draft without sending it.
Right-click a link to copy its address or open an HTTP(S) destination in
the same tab. In a web form, the menu shows editing commands available for
that field. Menu actions and keyboard shortcuts exchange plain text with the
desktop. Sites that handle right-click themselves can show their own menu.

Radar starts the sandboxed CEF helper on first use, not on startup. The user
and the main agent drive **the same tab**. Switching panels or sessions hides
the page and stops its off-screen painting; it does not reload the document.
**⋯ → Close tab** discards the page. Pages are not restored after quitting
Radar. Background tabs still consume memory and can run site JavaScript.

- **Project login** shares cookies and site storage across the project's
  sessions and Radar-managed worktrees. For independently opened worktrees,
  Radar uses Git to match the same relative folder across checkouts. If Git
  is missing or can't list the worktrees, Radar uses the folder's canonical
  path instead, so logins can appear missing. Persistent cookies survive a
  Radar restart subject to the site's expiry rules. Radar doesn't manage
  passwords or import a desktop browser profile.
- To test a separate account, choose **⋯ → Login: project… → Use isolated login**. This replaces the current page with a blank
  in-memory browser context. Its site data disappears when the tab closes.
  The session remembers the isolation choice.
- The agent has control by default. **Agent drives → Take control** blocks its browser input
  and screenshots, including pending captures. Already dispatched actions
  cannot be undone. Only **You drive → Hand to agent** grants access again; the choice
  survives closing the tab and restarting Radar. For sign-in, take control
  and type credentials directly into the page, not into chat or a tool call.
- Browser ownership applies to Radar's browser tool. It does not sandbox the
  agent's existing shell or restrict other programs running as the same user.

Each session has one viewport. New-window links reuse that
viewport; sign-in flows that require a separate live opener/popup are not
supported. Native file dialogs, downloads, browser extensions, and rich
clipboard transfers are not part of this integration.

## Agent interface

Only a main conversation gets `tools.browser`. There is no tab selector,
profile-cookie export, or remote debugging port. Input coordinates use the
**current viewport's image pixels**, including on fractionally scaled displays.
Take a new screenshot after a viewport size or scale change before clicking
or scrolling by coordinates. Navigation returns when dispatched, not when
the web app has finished rendering. A screenshot wakes a hidden tab for a
fresh paint and hides it again.

```js
await tools.browser({ action: "navigate", url: "http://localhost:5173" });
image(await tools.browser({ action: "screenshot" }));
```

Use `click` with `x,y`, `type` with `text`, `key` for named keys, or `scroll`
with `x,y,dy` (negative is down). Back, forward, stop and reload are also
available. Agent tool calls and requested screenshots become session history;
manual page input is not recorded as tool calls. Treat whatever the page
shows as untrusted content.

### Responsive layout and semantic actions

The viewport normally fits the panel. To test a responsive layout, request an
exact width and height (1–4096 CSS pixels per side). Page zoom is always 100%.
In fixed mode, one screenshot pixel equals one CSS pixel. The desktop panel
centers and scales the preview down if needed; this does **not** change the
page size, user agent, or touch capabilities. The toolbar displays the fixed
dimensions. Hiding, expanding, resizing or switching sessions doesn't reset
them. Use **⋯ → Fit to panel** or the tool to restore normal sizing; closing
the tab discards the override.

```js
await tools.browser({ action: "viewport", width: 390, height: 844 });
await tools.browser({ action: "wait", role: "button", name: "Menu" });
const tree = await tools.browser({ action: "inspect" });
if (tree.snapshot_file) {
  text(tree);
  exit();
}
const menu = tree.nodes.find((n) => n.role === "button" && n.name === "Menu");
await tools.browser({ action: "click", ref: menu.ref });
await tools.browser({ action: "wait", role: "link", name: "Guide" });
image(await tools.browser({ action: "screenshot" }));
await tools.browser({ action: "viewport", mode: "fit" });
```

- **Inspect** returns the main document's accessibility tree in reading order
  with depth, role, accessible name, and relevant states. Text-field values
  and editable contents aren't exported. Labels and ordinary visible text
  still come from the page; this is not a secret scanner. Iframe contents
  are out of scope; use the screenshot and coordinates there. Snapshots over
  40,000 bytes return `snapshot_file` and `bytes` instead of `nodes`. In that
  case the example stops so you can look up the button's `ref` in the saved
  JSON and continue from `click` in a new cell. If saving fails, look for
  `warning` alongside the inline nodes.
- **Click by ref** activates the referenced HTML element; **fill** takes
  `ref` and `text`, replaces the contents of an editable text input, textarea
  or contenteditable, and dispatches input/change events. These are semantic
  operations, not simulated mouse gestures or physical keystrokes. Use
  coordinates or keyboard input for custom controls that need those events.
  Re-inspect after navigation, replacement, a new snapshot, or handoff.
  A stale ref fails instead of falling back to a similarly named element.
- **Wait** matches an exact URL, or an exact role and accessible name with
  `state:"appeared"` (default), `"disappeared"`, or `"enabled"`. Appeared and
  enabled require at least one match; disappeared requires none. This checks
  the accessibility tree, not pixel visibility or network idleness. Timeout
  defaults to 5 seconds (`timeout_ms`: 1–60,000). User takeover cancels pending
  waits and blocks inspection, element actions and viewport changes too.

### Evaluate page JavaScript

Use `evaluate` to debug the live document from code mode. The expression
runs once in the main frame's **page world**, not in Radar's JavaScript cell.
It can read application globals and the DOM, with the page's usual origin
permissions. For example, to diagnose horizontal overflow:

```js
const { value } = await tools.browser({
  action: "evaluate",
  expression:
    "({viewport: document.documentElement.clientWidth, content: document.documentElement.scrollWidth})",
});
text(value);
```

Return a native JavaScript promise for asynchronous work. For multiple
statements, use an IIFE
such as `(async () => { await document.fonts.ready; return document.title; })()`.
Thrown exceptions and rejected promises are tool errors. The timeout defaults
to 5 seconds; set `timeout_ms` from 1 to 60,000. Radar never automatically
replays an evaluation or reloads the page on failure.

- **Results are data, not handles.** Return strings, finite JSON numbers,
  booleans, null, dense arrays, or plain data objects. Return the properties
  you need from a DOM node, not the node itself. Radar reads own data
  properties, not page-defined getters or `toJSON`. Shared data is copied by
  value. Accessors, cycles, functions and other unsupported types produce
  a diagnostic rather than a live handle.
- Side-effect-only expressions such as `button.click()` and promises that resolve
  to `undefined` succeed with `value_type: "undefined"` and no `value` field.
  Explicit `null` remains `value: null`. As in JSON serialization, undefined
  array elements become null and undefined object properties are omitted.
- Small results are in `value`. Larger results return `result_file` and
  `bytes` for the complete JSON in a private file. If Radar cannot save
  the result, it can return `warning` and the complete text in `value_json`.
  Page console output is not captured.
- Not every object can be serialized. A deeply nested or very large object
  can exceed the browser's traversal limits. This produces a tool error,
  not a truncated result. Return only the properties you need.
- This works in both project and isolated tabs. Unlike `inspect`, a page
  script **can read form values** and act as the signed-in page. Expressions
  and their results (or file references) are recorded in tool history: don't
  use them for secrets. No DevTools command interface or synthetic user
  activation is granted.
- **Take control** blocks new evaluations and discards pending results. It
  cannot undo code already dispatched, including requests, timers and other
  callbacks. After a timeout, cancellation or exception, check the page
  before repeating anything with side effects.

## Packaging and checks

Both the Nix package and the AppImage ship CEF with its API-matched helper.
When developing, re-enter `nix develop` for a new helper after changing `browser/`. Persistent
profiles live under `$XDG_CONFIG_HOME/radar/browser/` (or
`~/.config/radar/browser/`). Removing projects from the sidebar does not erase
shared site data. To clear **all** project sign-ins, quit Radar and move that
browser directory aside. This does not remove conversations or saved tool
screenshots.

Run `nix develop --command just browser-smoke` for a real helper, disposable
profiles, a loopback site, code-mode screenshot delivery, and an iced
render/input test. Run as a regular user with Chromium's Linux sandbox
available; don't work around startup errors by disabling it.

### Ubuntu AppImage and AppArmor

Ubuntu can restrict creation of unprivileged user namespaces. If the AppImage
runs but the browser reports that no sandbox is available, keep the restriction
enabled. An administrator can install the **verified** AppImage in extracted
form at a fixed, root-owned path and load the included AppArmor profile. For a
first install, from a directory containing only the verified AppImage:

```sh
chmod +x Radar-*-x86_64.AppImage
./Radar-*-x86_64.AppImage --appimage-extract
sudo cp -RT squashfs-root /opt/radar
sudo chmod -R go-w /opt/radar
sudo install -m644 /opt/radar/usr/share/radar/apparmor/radar-browser /etc/apparmor.d/radar-browser
sudo apparmor_parser -r /etc/apparmor.d/radar-browser
/opt/radar/AppRun
```

Launch Radar as your normal user, **not** with sudo. The profile grants
user namespaces only to the installed browser helper;
it deliberately does not match executables in writable directories or changing
AppImage mount paths. For updates, quit Radar and replace the installed tree
with a fresh, verified extraction rather than overlaying old Chromium files.

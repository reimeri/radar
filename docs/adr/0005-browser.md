# 5. Bind browser actions to the tab and its current driver

The user and agent share a [browser tab](../browser.md). An operation can
finish after the user takes control, closes the tab or replaces its login.
Checking permission only at dispatch would let a late screenshot or script
result cross that boundary.

Radar owns tab identity, driver changes and host lifetime. Requests use a
private connection to the sandboxed CEF helper, not a debugging port.
A result still has to belong to the same tab and driver after asynchronous
processing. Taking control can suppress results but cannot undo actions
already dispatched. Browser ownership does not restrict local shell access.

## Page and host boundaries

- A resized panel may still display an old frame. Its coordinates are not
  valid for the new surface. Similarly, a semantic action targets the node
  from inspection, not whatever element now has focus or a matching label.
- Right-clicks use the original window position for Radar's popup, even in
  a scaled preview. CEF returns the page context asynchronously, without a
  request ID. The helper matches the latest press in view coordinates,
  allowing one DIP for fractional-scale rounding. The menu belongs to that
  request and frame; a change of selection, focused node or document
  invalidates it, including any outstanding menu paste. For keyboard paste
  the browser writer reads the captured Wayland offer in input order, so
  later keystrokes cannot overtake the paste or block the window thread.
- Reading a JavaScript value can run page code. Calling a getter or
  `toJSON` while collecting a result could perform an action the requested
  expression never did. [Evaluation](../browser.md#evaluate-page-javascript)
  returns data properties, not handles. An expression can have side effects
  even if collecting its result fails. That's why Radar opens a private
  output file before dispatch: the size isn't known yet and rerunning the
  script to recover lost output could repeat an action.
- The evaluation decoder checks escaped UTF-16 surrogate pairs before
  parsing inspector JSON. The JSON parser also rejects lone surrogates, but
  constructing its diagnostic for a long malformed string can cost more
  than decoding a valid result. The fast check only needs the surrogate
  ranges and escape boundaries; the parser still validates JSON syntax.
- CEF callbacks can release their buffers on return and tab closure can be
  synchronous. The [host](../../browser/host.cc) copies callback data before
  handing it to workers. Shutdown needs to allow cookie flushing; unexpected
  exit also requires cleaning up renderer processes.

## CEF upgrades

Chromium changes the stack guard in forked children that return through
`CefExecuteProcess` ([CEF #3912](https://github.com/chromiumembedded/cef/issues/3912)).
That explains `NO_STACK_PROTECTOR` on the Linux call path.

Chromium 151's reader-mode observer assumed every page had a Chrome tab.
In Alloy this could crash the helper *after* a soft navigation changed the
URL ([Radar #19](https://github.com/reimeri/radar/issues/19)). CEF
[fixed the lookup](https://github.com/chromiumembedded/cef/issues/4234)
and [Chromium 158 handles a missing tab directly](https://chromium.googlesource.com/chromium/src/+/5ff9b21a37fbc784561076fb23670ae4694bb605/chrome/browser/ui/read_anything/read_anything_soft_navigation_observer.cc).
Radar no longer disables reader mode. Keep `native_browser_spa_link_keeps_rendering`
checking the paint triggered by the soft-navigation entry, not just the URL.

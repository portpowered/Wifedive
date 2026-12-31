- `computer-use/list-windows` takes `{sessionId}`. It lists allowed windows, frontmost first, with IDs and titles.
- `computer-use/observe` takes `{sessionId, windowId}`. Omit `windowId` for the front window.
  Use the returned `observation` to read the window, image and `observationId`.
- `computer-use/open` takes `{sessionId, app}` or `{sessionId, url}`. Include `app` to choose a browser.
- `computer-use/focus-window` takes `{sessionId, windowId}`. It brings the window to the front.
- `computer-use/perform-actions` runs a list in the observed window. Include `sessionId`, the latest
  `observationId`, an `actions` array and `"observeAfter": {}` in the body.
- `computer-use/stop-actions` takes `{sessionId}` and stops a running list.

On macOS, the chat window may still have focus. Before the first input, use `focus-window` on the
requested window, then `observe` that window. A background screenshot is fine for reading.
Only the top window of an app can be focused this way. If focus fails, ask the user to bring the
requested window forward. Never substitute another window.

Positions are pixels in the latest image. Group steps you are sure of, for example a click
in a field and its text. Stop the list where you need to look before continuing.
Use actions like these in the array.

- `{"type":"CLICK","position":{"x":20,"y":30}}` accepts optional `button`, `count` and `holdMs`.
- `{"type":"TYPE_TEXT","text":"Example"}` types the whole text.
- `{"type":"KEY_PRESS","key":"n","modifiers":["CONTROL"]}` presses a shortcut. Use key names such as `Enter`, `Tab` or `ArrowDown`.
- `{"type":"MOVE","position":{"x":20,"y":30}}` moves the pointer.
- `{"type":"SCROLL","position":{"x":20,"y":30},"deltaY":2}` scrolls down.
- `{"type":"DRAG","path":[{"x":20,"y":30},{"x":40,"y":50}]}` uses 2 to 64 points.
  For freehand drawing, follow the shape in one drag. A line tool draws one straight segment per drag.
- `{"type":"WAIT","durationMs":200}` pauses.

Check `outcome` and `completedActions`. Verify the returned `observation` image and use its new
`observationId` for the next input. If the image is absent, observe again.
If the outcome is `STOPPED` or `UNKNOWN`, the list ended early. Check `stopReason`.
For `STALE_OBSERVATION`, check the target and whether the user took over. If the user hasn't
interrupted, restore focus as needed and observe again. For `USER_ACTIVE`, `STOP_REQUESTED`
or a user takeover, stop and ask before continuing. Never repeat an action with an unknown outcome.
Before sending a message, buying, deleting or making another consequential change, ask and wait for confirmation.

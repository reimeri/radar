# Chat activity

While a turn runs, **Working** appears between the prompt and the first signs
of progress, and during quiet gaps. With an empty composer, click **Stop** to
interrupt the turn. Typing or attaching a file changes the button to **Steer**
so you can send more instructions without stopping.

## Activity panel

Open **Panels** (F4) and choose **Activity**. Pin it there for a shortcut
on the right. Use the sliders button beside the date to change or reset
filters. Project, model and agent filters carry across the three tabs.

- **Overview** compares usage with the previous period and shows project
  totals, generation speed and token details. Each token counts once toward
  the total: cached input, reasoning and compaction are separate from the
  remaining input and output. Change the metric, select a
  project to filter, or click a bar to explore its dates in Calendar.
  **Usage limits** plots the signed-in account's remaining percentage for
  the same dates, regardless of project, model or agent filters. Switch
  between 5-hour and weekly limits when both are available. Hover over the
  plot for readings or over markers for resets, exhaustion, restorations
  and plan changes. Widen the panel to see more dates along the time axis.
- **Calendar** starts with the month's hourly prompt distribution and top
  sessions ranked by the selected metric. Select a day to see its hours and
  sessions, then select it again to return to the whole month. Use the month
  arrows to browse, or click the month to return to the current month.
- **Performance** uses completed turns for the duration histogram, median
  and 90th percentile. **Longest turns** also lists running, stopped, failed
  and interrupted turns. Tool statistics appear separately.
  Expand a turn to see model, tool and subagent timing and jump to the
  conversation. Overlapping agents contribute separately to total work time.

Radar retains activity for one year. Deleting a session removes its
navigation link but keeps its statistics. Older token records without a
known session appear as unattributed usage.

Limit history starts when Radar first observes a limit. It includes usage
outside Radar. Dashed lines connect readings more than three hours apart
or separated by a failed poll or missing limit window. Radar
infers automatic resets from the reported deadline and later readings.
It marks resets made in Radar separately, including likely resets when
confirmation was interrupted. Other increases appear as restorations.

The shaded area covers **Now** to the next reset. Its width reflects the
time left, with a little extra space to keep short forecasts hoverable.
Follow the dashed line to see how much you’re projected to have left at
any point. The open circle marks the estimate just before reset or, if
you’ll run out sooner, when you’ll reach 0%. In that case the chart also
shows a countdown.

The forecast uses your average usage since the current limit window
started. Changing the history range doesn’t affect it. Radar needs a
recent reading and a known upcoming reset to show a forecast.

## Reading and searching

- Select text and right-click **Copy** or press Ctrl+C, including across messages and
  offscreen tool rows. Double-click selects a word; triple-click selects a
  paragraph or a logical line in code and tool output. Drag to extend by the
  same unit.
- Right-click a selection and choose **Quote in prompt** to append a Markdown
  quote to the current draft without sending it or changing the clipboard.
  Undo removes the quote in one step. **Find in conversation** searches for
  selected text within a user message or one rendered reply block.
- Without selecting text, right-click a message, code block, equation, link
  or expanded tool to copy its source, destination or output.
- Right-click the composer, notes, questionnaire answers or a text field for
  editing commands. Where available, spelling suggestions appear above them.
- Ctrl+F searches user messages and rendered assistant replies, including
  code. The search is literal and case-insensitive. Enter and Shift+Enter
  move between matches. Find can unfold a prompt and scroll within wide
  code. It doesn't search tool activity, the sidebar or files on disk.
- In a wide chat, use the prompt markers on the left to jump between user
  messages. If you scroll up and switch sessions, Radar remembers where you
  were reading while the app stays open. Chats left at the bottom follow
  new messages.

## Activity groups

Reasoning, tool calls and subagent completions appear in collapsed groups
between messages. Expand a group to inspect individual calls and failures.
It stays open or closed as new results arrive. A group summary counts
completed calls whether or not they succeeded; it isn't a list of failures.

- Expand reasoning to read the available summaries in order.
- **Execution details** shows successful `exec` and `wait` wrappers around
  nested calls in chronological order. Failed wrappers and calls with no
  nested activity are shown directly.
- A [subagent](subagents.md) completion includes its status and a link to
  the child conversation. A successful spawn alone doesn't mean the
  assignment succeeded.

A yellow dot means running, green means success and red means failure or
interruption. For `exec_command` the dot follows the **process**: returning
a session ID isn't an exit. The status updates without polling, even across
session switches. After restart an unfinished process is marked interrupted;
the recorded output remains available. Each `write_stdin` poll or input is
a separate call.

## Expanded tool details

Shell calls show the decoded **Command** with its original line breaks and
indentation, followed by any other **Arguments**. Other calls show formatted
JSON when possible. Choose **Raw input** to see the original serialized
input. Changing that view clears selections in the entry because the text
positions change. Short previews and formatting don't change stored input
or output. For large results, see [output and cancellation](code-mode.md#output-and-cancellation).

You can [stop a single tool](code-mode.md#stopping-a-single-tool) without
stopping the turn.

## Session attention

Opening a stopped session acknowledges existing errors, including child
failures and restart interruptions. For an error that arrives while you're
already there, press Escape or revisit the session. Acknowledgement survives
restart; it doesn't erase diagnostics, retry work or clear later failures.

While work is active, Escape can stop it. Menus, dialogs and panels take
precedence. Viewing a [questionnaire](questionnaires.md) doesn't clear it:
answer or dismiss it separately. See [sidebar status](notifications.md#sidebar-status-and-unchecked-completion)
for the difference between errors, questions and unread completions.

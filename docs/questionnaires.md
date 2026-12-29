# Questionnaires

Use `tools.ask_user_async` in the main conversation when a decision needs user input.
Never assume an answer. Work only on tasks independent of the decision; if nothing
can proceed without the answer, end the turn. Submission resumes the conversation.
Review and Explore cannot post questionnaires.

```js
text(await tools.ask_user_async({
  questions: [{id: "audience", question: "Who will read the report?", kind: "text"}]
}));
```

The tool returns the JSON string `{"accepted":true}` once the request is saved.
This is a receipt, not the user's answer. There is nothing to poll or collect.
The **Question** panel shows requests in posting order.

The request belongs to the conversation. Finishing or stopping a turn, switching
sessions, or restarting Radar does not dismiss it. Restoring it does not start
a turn or replay a notification. Partially edited answers and undo history are
in-memory UI drafts, not saved answers.

- **Submit** sends one user message with the request ID, question IDs and prompts,
  and complete answers in order. It steers a running agent at the next response
  boundary, or starts a new turn if the agent has finished or stopped.
  You can find and copy questions and answers in chat. Hover over a
  shortened prompt to read it in full.
- **Esc** dismisses the current request, even when collapsed, without sending a
  message or starting or stopping agent work. Menus, dialogs, search and side
  panels handle Esc first.
- Submitting or dismissing leaves the ordinary composer draft alone.
  Answer text is literal. File tags and skill mentions can take effect if you
  later [fork the reply](session-forks.md) and send it from the composer.
  Attachments follow their answer in chat and in the agent message.
  If saving fails, the panel retains the draft for retry.

## Dictation

Click the microphone beside **Next** or **Submit** to dictate into a text
answer or a custom response. **Stop** sends the recording for transcription.
**Esc** cancels dictation without dismissing the question. If a preset is
selected, it stays selected until dictation succeeds.

The draft remains visible. Editing that answer, navigating the questionnaire
and submitting are paused while dictating. The transcript is inserted at the
caret or replaces the selection as one undoable edit. Review it before
continuing: dictation never advances or submits an answer.

Radar shares one recorder between chat, answers and Notes. Sign in to ChatGPT
to use it. If transcription fails or recording reaches the five-minute limit,
Radar keeps usable audio in memory. Click the retry button to transcribe it
or press **Esc** to discard it.

## Validation and limits

- 1–24 questions with unique, nonblank IDs of at most 128 UTF-8 bytes.
- Nonblank question text; `kind` is `select` or `text`.
- Select questions require 1–20 nonblank string options. The UI always provides
  a custom answer field; agents must not include it in `options`.
- Text questions ignore `options`. Unknown request/question fields are rejected.
- The complete serialized request is limited to **1 MiB**, checked before parsing.
- Answers must contain non-whitespace text. Otherwise their contents are preserved,
  including leading/trailing whitespace and multiline text.
- Answers have no questionnaire-specific byte or line cap.

## UI behavior

The non-modal **Question** panel replaces the composer. Chat,
selection/copy, sidebar navigation, search and settings remain available. Sessions
with pending questions appear under **Needs attention**, ahead of Working.

Choose an option or type a custom answer. **Edit** copies a preset into
the custom field without changing the preset. If there's already a different
draft, choose whether to keep or replace it. Each answer has its own undo
history and [spell check](spellcheck.md). Switching questions, collapsing
the panel or visiting another session keeps the drafts. Undo can't retract
a submission.

Paste or drop [attachments](images.md#attach-files-to-chat) onto the
expanded panel. The strip shows only the current answer's files. A drop
belongs to the answer on screen when Wayland delivers the filenames, so
wait for the tiles before switching questions. Attachments don't replace a
text answer or selection. **Submit** sends all answers together once the
imports finish. Unsubmitted attachments don't survive restart.

While the expanded panel is focused:

| Keys | Action |
| --- | --- |
| Up/Down, 1–9, 0 for option 10 | Select an option |
| E | Edit selected predefined option |
| Enter / Tab | Next or Submit |
| Shift+Tab | Back |
| Shift+Enter | Newline in text |
| Ctrl+Z / Ctrl+Y | Undo / redo a text edit in the focused answer editor |
| Ctrl+Backspace / Ctrl+W | Delete previous word, or selected text |

When editing text, letters, digits and arrows edit the answer instead of
selecting options. In replacement confirmation, Tab or Left/Right switches
actions; Enter activates.

For local validation and UI tests, run `just test questionnaire` inside
`nix develop`.

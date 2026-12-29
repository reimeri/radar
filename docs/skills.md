# Local skills

Skills are workflows an agent can choose when relevant. Unlike `AGENTS.md`,
a skill's Markdown instructions are not automatically included in every chat.

## Where to put a skill

Create `<root>/<skill-folder>/SKILL.md`. Radar looks in these roots:

- **Repo:** `.agents/skills/` in the selected project folder and each ancestor
  up to and including its nearest Git root. Outside Git, only the selected
  folder is checked. Opening a repository root does not activate its subprojects' skills.
- **Personal:** `~/.agents/skills/`, across all projects.

For example, this repository has
[`update-openai-models`](../.agents/skills/update-openai-models/SKILL.md).
A minimal skill looks like this:

```markdown
---
name: review-migration
description: Review a database schema migration before it ships.
---

Read the proposed migration and check whether existing rows remain valid.
```

Use lowercase letters, digits and hyphens for the name. Radar skips a skill
and reports a discovery warning if the YAML front matter exceeds 64 KiB,
the description is blank or the optional `agents/openai.yaml` is malformed.

Names can repeat. The picker shows a person icon for personal skills or a
folder icon for repo skills, followed by the identifier and description.
Hover over the icon to see the scope.
Symlinks to the same `SKILL.md` give one skill multiple identifiers, not
separate picker entries. Radar reads local skills; it does not install
packages, register new tools or execute anything during discovery.

## How to use a skill

- **Implicit:** describe the task. Main agents and read-only subagents receive
  a developer message listing names, descriptions and paths, separate from the
  base prompt. An agent can open a matching skill and its references as needed.
  Setting `policy.allow_implicit_invocation: false` in the skill's
  `agents/openai.yaml` keeps it out of that catalog without hiding it from the picker.
- **Explicit:** type or paste an identifier at the start of a word, or use the
  `$` picker (click or Up/Down and Tab/Enter; Escape dismisses it).
  **Color means Radar recognizes the skill.** Unknown or ambiguous identifiers
  stay uncolored and are sent as ordinary text. Escaped dollars, code examples
  and Markdown links also stay literal.

The picker inserts the shortest unambiguous identifier:

| When | Example |
| --- | --- |
| The name is unique | `$review` |
| The name repeats, but the folder and name identify one skill | `$Tools/review` |
| Both scopes use the same folder and name | `$project/Tools/review` or `$global/Tools/review` |

Folder names are case-sensitive. If two project directories define the same
folder and name, the one nearest the selected project folder wins. You can
always use a longer unambiguous identifier, even after a duplicate disappears.
Use the same quotes and escapes as for `@` file tags: `$"My Workflow/review"`.

The composer, copied text, saved drafts and chat keep the identifier you wrote.
Radar rediscovers skills when the picker opens or refreshes and when you send
(including steering or sending a fork draft). For each resolved skill the
agent receives a full Markdown link and the file's contents as user context,
not developer instructions. Retrying an accepted submission uses the captured
instructions even if the file changes. Catalog changes are appended to the
conversation rather than editing earlier messages.

Skills do not grant permissions or change a subagent's role. Only use skills
you trust: Radar's existing shell tools run with your user privileges.

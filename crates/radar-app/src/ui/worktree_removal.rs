use super::Message::Worktree as msg;
use super::worktrees::{Action, Operation};
use super::*;
use crate::worktrees::{Change, Checkout, Removal};
use iced::widget::column;

#[derive(Clone, Debug)]
pub(super) enum Dialog {
    Stop { tree: Arc<Checkout>, jobs: Vec<Job> },
    Remove { review: Arc<Removal>, backup: bool },
}

#[derive(Clone, Debug)]
pub(super) struct Job {
    id: String,
    title: String,
    commands: Vec<String>,
}

impl App {
    pub(super) fn ask_remove_worktree(&mut self, path: PathBuf) -> Task<Message> {
        let (Some(Ok(repo)), Some(h)) = (&self.worktrees.repo, &self.harness) else {
            return Task::none();
        };
        let Some(tree) = repo.trees.iter().find(|t| t.path == path && !t.primary) else {
            return Task::none();
        };
        if !self.sending.is_empty() || self.composer_importing() {
            return Task::none();
        }
        self.modal = None;
        let mut jobs = Vec::new();
        for c in h.all().into_iter().filter(|c| c.is_executing_in(&path)) {
            let session = c.view();
            let commands = session
                .entries
                .iter()
                .filter_map(|entry| match &entry.kind {
                    EntryKind::Tool {
                        name,
                        input,
                        complete,
                        failed,
                        command_status,
                        ..
                    } if name == "exec_command"
                        && activity::tool_status(*complete, *failed, *command_status)
                            == CommandStatus::Running =>
                    {
                        Some(activity::tool_preview(name, input))
                    }
                    _ => None,
                })
                .collect();
            jobs.push(Job {
                id: session.id.clone(),
                title: session.title.clone(),
                commands,
            });
        }
        if jobs.is_empty() {
            return self.worktree_action(Action::Run(Operation::Review(path)));
        }
        self.modal = Some(Modal::Worktree(Dialog::Stop {
            tree: Arc::new(tree.clone()),
            jobs,
        }));
        Task::none()
    }

    pub(super) fn confirm_worktree(&mut self, dialog: Dialog) -> Task<Message> {
        self.modal = None;
        let op = match dialog {
            Dialog::Stop { tree, jobs } => {
                let h = self.harness.as_ref().expect("worktree session");
                let parents: HashSet<_> = jobs.iter().map(|job| h.family_id(&job.id)).collect();
                for id in parents {
                    self.stop_agent(id);
                }
                Operation::Review(tree.path.clone())
            }
            Dialog::Remove { review, backup } => {
                Operation::Remove(review, backup.then(|| self.modal_input.trim().to_owned()))
            }
        };
        self.worktree_action(Action::Run(op))
    }

    pub(super) fn worktree_removal_view<'a>(&'a self, dialog: &'a Dialog) -> Element<'a, Message> {
        let colors = &self.preset().colors;
        let tree = match dialog {
            Dialog::Stop { tree, .. } => tree.as_ref(),
            Dialog::Remove { review, .. } => &review.tree,
        };
        let path = &tree.path;
        let mut tags = Vec::new();
        if self.current().is_some_and(|s| s.project.starts_with(path)) {
            tags.push("This session".to_owned());
        }
        if !tree.available {
            tags.push("Missing".into());
        } else if !tree.managed {
            tags.push("Outside Radar".into());
        }
        let (title, body, info, side, confirm) = match dialog {
            Dialog::Stop { jobs, .. } => (
                "Stop work before removal?",
                running_jobs(jobs, colors),
                "Stopping keeps your edits. You’ll confirm removal separately.".to_owned(),
                theme::button(Icon::MessagesSquare.label("View session", 13.))
                    .on_press(msg(Action::ViewSession(jobs[0].id.clone()))),
                theme::primary_action("Stop & review…"),
            ),
            Dialog::Remove { review, backup } => {
                let locked = tree.lock.is_some();
                let ignored = review.changes.iter().all(|f| f.status == *b"!!");
                let count = review.changes.len();
                if count > 0 {
                    let kind = if ignored { "ignored" } else { "local" };
                    let item = if count == 1 { "item" } else { "items" };
                    tags.push(format!("{count} {kind} {item}"));
                }
                let (title, side, effect) = if tree.available {
                    (
                        if locked {
                            "Unlock and remove worktree?"
                        } else {
                            "Remove worktree?"
                        },
                        theme::button(Icon::FolderOpen.label("Open folder", 13.))
                            .on_press(msg(Action::OpenFolder(path.clone()))),
                        "This permanently deletes the worktree folder.",
                    )
                } else {
                    (
                        "Forget missing worktree?",
                        theme::button(Icon::RefreshCw.label("Check again", 13.))
                            .on_press(msg(Action::AskRemove(path.clone()))),
                        "Only the Git registration is removed. Files on disk are untouched.",
                    )
                };
                let keep = if tree.branch.is_some() {
                    "You keep your branch, chat history and drafts."
                } else {
                    "You keep your chat history and drafts."
                };
                let (action, unlock) = if !tree.available {
                    ("Forget worktree", "Unlock & forget")
                } else if review.warning.is_some() {
                    ("Remove anyway", "Unlock & remove anyway")
                } else if !ignored {
                    ("Discard changes & remove", "Unlock, discard & remove")
                } else {
                    ("Remove worktree", "Unlock & remove")
                };
                let action = if locked { unlock } else { action };
                (
                    title,
                    self.removal_details(review, *backup, ignored),
                    format!("{effect}\n{keep}"),
                    side,
                    theme::action(action).style(theme::danger),
                )
            }
        };
        let (project, badge) =
            self.session_project_label(&self.current().expect("worktree session").project, 34.);
        let name = format!("{project} / {}", tree.label);
        let target = row![
            badge,
            column![
                row![
                    ellipsized_text(&name, 15., None),
                    text(tags.join(" · ")).size(11).color(colors.warning)
                ]
                .spacing(6)
                .align_y(iced::Center),
                path_label(path, 12., colors.muted)
            ]
            .spacing(4)
            .width(Fill),
            icon_tip(
                theme::button(Icon::Copy.view(15.))
                    .on_press(msg(Action::Copy(path.clone())))
                    .style(theme::text_button),
                "Copy path"
            )
        ]
        .spacing(12)
        .align_y(iced::Center);
        container(
            column![
                row![
                    text(title).size(23).width(Fill),
                    theme::button(Icon::X.view(18.))
                        .style(theme::text_button)
                        .on_press(Message::Dismiss)
                ]
                .align_y(iced::Center),
                container(target).padding(12).style(theme::panel_card),
                body,
                row![
                    Icon::Info.colored(16., colors.muted),
                    text(info).size(13).style(theme::muted)
                ]
                .spacing(8),
                row![
                    side.style(theme::text_button),
                    space().width(Fill),
                    theme::cancel("Cancel").on_press(Message::Dismiss),
                    confirm.on_press(Message::Confirm)
                ]
                .spacing(10)
                .align_y(iced::Center)
            ]
            .spacing(16),
        )
        .width(556)
        .padding(28)
        .style(card)
        .into()
    }
    fn removal_details<'a>(
        &'a self,
        review: &'a Removal,
        backup: bool,
        ignored: bool,
    ) -> widget::Column<'a, Message> {
        let colors = &self.preset().colors;
        let tree = &review.tree;
        let mut body = column![].spacing(12);
        let mut available = self.window_height - 350.;
        if let Some(reason) = &tree.lock {
            available -= 32.;
            let lock = if reason.is_empty() {
                "Locked by Git".into()
            } else {
                format!("Git lock: {reason}")
            };
            body = body.push(
                row![
                    Icon::CircleAlert.colored(16., colors.warning),
                    tooltip(
                        ellipsized_text(&lock, 14., Some(colors.warning)),
                        text(lock).size(12),
                        tooltip::Position::Top
                    )
                    .style(card)
                ]
                .spacing(8)
                .align_y(iced::Center),
            );
        }
        if review.unreferenced > 0 {
            available -= 86.;
            let count = review.unreferenced;
            let what = if count == 1 {
                "One commit".to_owned()
            } else {
                format!("{count} commits")
            };
            let mut save = row![
                widget::checkbox(backup)
                    .size(17)
                    .text_size(13)
                    .label("Save commits to a new branch")
                    .on_toggle(|v| msg(Action::Backup(v))),
            ]
            .spacing(12)
            .align_y(iced::Center);
            if backup {
                save = save.push(
                    text_menu::Input::Modal
                        .view("Branch name", &self.modal_input)
                        .padding(7)
                        .size(13)
                        .style(theme::input),
                );
            }
            body = body
                .push(text(format!("{what} could be lost without a branch.")).size(14))
                .push(save);
        }

        if !tree.available {
            return body.push(text("Forgetting can discard staged changes. If the drive is offline, reconnect it and check again.").size(14));
        }
        let files = &review.changes;
        if let Some(error) = &review.warning {
            available -= 60.;
            body = body
                .push(
                    text("Git couldn’t check all files. You may lose unlisted changes.")
                        .size(14)
                        .color(colors.warning),
                )
                .push(container(scroll(text(error).size(12))).max_height(45));
        } else if !files.is_empty() {
            let warning = if ignored {
                "Git can’t restore ignored files. Copy what you need first."
            } else {
                "Copy any changes or files you want to keep first."
            };
            body = body.push(text(warning).size(14));
        }
        if !files.is_empty() {
            body = body.push(
                container(scroll(column(files.iter().map(|f| change_row(f, colors)))))
                    .padding(7)
                    .max_height(available.clamp(48., 194.))
                    .style(theme::panel_card),
            );
        }
        body
    }
}

fn running_jobs<'a>(jobs: &'a [Job], colors: &theme::Colors) -> widget::Column<'a, Message> {
    let mut rows = column![].spacing(8);
    for job in jobs {
        rows = rows.push(
            row![
                Icon::Bot.colored(16., colors.accent),
                ellipsized_text(&job.title, 14., None),
                theme::button(Icon::ArrowUpRight.view(16.))
                    .style(theme::text_button)
                    .on_press(msg(Action::ViewSession(job.id.clone())))
            ]
            .spacing(8)
            .align_y(iced::Center),
        );
        for command in &job.commands {
            rows = rows.push(icon_tip(
                ellipsized_text(command, 12., Some(colors.muted)),
                command,
            ));
        }
    }
    column![
        text("Stop these sessions, their subagents and commands to review this worktree.").size(14),
        container(scroll(rows))
            .max_height(190)
            .padding(10)
            .style(theme::panel_card)
    ]
    .spacing(12)
}

fn path_label(path: &Path, size: f32, color: Color) -> Element<'_, Message> {
    let full = path.to_string_lossy();
    let mut chars = full.grapheme_indices(true);
    let short = match (chars.nth(20), chars.nth_back(21)) {
        (Some((left, _)), Some((right, _))) => format!("{}…{}", &full[..left], &full[right..]),
        _ => full.to_string(),
    };
    tooltip(
        ellipsized_text(&short, size, Some(color)),
        text(full).size(12).wrapping(text::Wrapping::WordOrGlyph),
        tooltip::Position::Top,
    )
    .style(card)
    .into()
}

fn change_row<'a>(file: &'a Change, colors: &theme::Colors) -> Element<'a, Message> {
    let (label, color) = match &file.status {
        b"!!" => ("Ignored", colors.muted),
        b"??" => ("Untracked", colors.success),
        b"AA" | b"DD" | [b'U', _] | [_, b'U'] => ("Conflict", colors.danger),
        b" D" => ("Deleted", colors.danger),
        [b' ', _] => ("Modified", colors.warning),
        [_, b' '] => ("Staged", colors.accent),
        _ => ("Staged + edited", colors.warning),
    };
    let label = match file.bytes {
        Some(n) if n >= 1 << 30 => format!("{:.1} GiB", n as f64 / (1 << 30) as f64),
        Some(n) if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / (1 << 20) as f64),
        Some(n) if n >= 1 << 10 => format!("{:.1} KiB", n as f64 / 1024.),
        Some(n) => format!("{n} bytes"),
        None => label.to_owned(),
    };
    let icon = if file.path.as_os_str().as_encoded_bytes().ends_with(b"/") {
        Icon::Folder
    } else {
        Icon::File
    };
    row![
        icon.colored(15., colors.muted),
        path_label(&file.path, 13., colors.text),
        text(label).size(12).color(color)
    ]
    .height(30)
    .spacing(10)
    .padding([0, 8])
    .align_y(iced::Center)
    .into()
}

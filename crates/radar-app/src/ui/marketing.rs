use super::*;

impl App {
    pub(super) fn stage_marketing_session(&mut self) {
        let workspace = Path::new("/workspace");
        for name in ["celestial-observatory", "star-map", "ridge-survey"] {
            self.catalog.projects.push(Project {
                path: workspace.join(name),
                favorite: true,
                display_name: None,
                stashed: false,
            });
        }
        let project = workspace.join("atlas");
        let branch = "tile-cache";
        let worktree = workspace.join("worktrees").join(branch);
        let harness = self.harness.as_ref().expect("isolated capture storage");
        let mut session = Session::new(worktree.clone(), &self.catalog.settings);
        session.title = "Keep map tiles warm".into();
        for (title, minutes_ago) in [
            ("Tune the contour palette", 24),
            ("Label trail junctions", 85),
            ("Import elevation tiles", 180),
        ] {
            let mut earlier = Session::new(project.clone(), &self.catalog.settings);
            earlier.title = title.into();
            earlier.updated = session.updated - minutes_ago * 60;
            harness.insert(earlier);
        }

        let mut waiting = Session::new(project.clone(), &self.catalog.settings);
        waiting.title = "Choose a distance unit".into();
        waiting.updated = session.updated - 5 * 60;
        smoke::post_fixture_question(
            &mut waiting,
            "distance-unit",
            r#"{"questions":[{"id":"unit","kind":"select","question":"Which unit should trail distances use by default?","options":["Kilometers","Miles"]}]}"#,
        );
        harness.insert(waiting);

        let user = |sent_at, text: &str| {
            Entry::new(
                EntryKind::User {
                    questionnaire: None,
                    skill_links: vec![],
                    skills: vec![],
                    tagged_files: vec![],
                    attachments: vec![],
                    sent_at,
                    steering: false,
                },
                text,
            )
        };
        let reply = |final_at, text: &str| Entry::new(EntryKind::Reply { final_at }, text);
        let command = |cmd: &str, output: &str, complete: bool| {
            Entry::new(
                EntryKind::Tool {
                    name: "exec_command".into(),
                    input: serde_json::json!({ "cmd": cmd }).to_string(),
                    output: output.into(),
                    complete,
                    failed: false,
                    command_status: None,
                    cell_id: None,
                    parent: None,
                    media: vec![],
                    web: None,
                },
                "",
            )
        };
        session.entries = vec![
            user(1_750_000_123, "If I pan away from a trail and come straight back, the tiles flash gray. Are we fetching them twice?"),
            command("rg -n 'retain|remove' src/map", "src/map/viewport.rs:84:        tiles.retain(|id, _| visible.contains(id));", true),
            command("cargo run --example trace_pan -- ridge-loop", "ridge-loop: 18 unique tiles, 30 fetches", true),
            reply(Some(1_750_000_188), "Yes. As soon as a tile leaves the viewport, we drop it. On the ridge loop we fetched 30 tiles for just 18 distinct locations."),
            user(1_750_000_239, "Keep the last few tiles around, but cap the cache at 32 MiB. A long hike shouldn’t keep eating memory."),
            reply(None, "I’ll count decoded bytes, not tiles: a high-resolution tile takes four times as much room. Only offscreen tiles count toward the cache budget."),
            command("cargo test --test tile_cache", "test revisit_without_fetch ... ok\ntest evicts_to_byte_budget ... ok", true),
            command("cargo run --example trace_pan -- ridge-loop", "ridge-loop: 18 unique tiles, 18 fetches", true),
            reply(None, "Backtracking now reuses all 12 tiles on the return leg. The cache drops the **least recently used** offscreen tiles first. I’ll check peak usage on the longer route, too."),
            command("cargo bench --bench map_pan -- long-route", "", false),
        ]
        .into();
        self.git.insert(
            project.clone(),
            crate::git::Info::Changes {
                unreadable: 0,
                branch: "main".into(),
                added: 0,
                removed: 0,
            },
        );
        self.catalog
            .worktree_origins
            .insert(worktree.clone(), project);
        self.sidebar_branches
            .insert(worktree.clone(), branch.into());
        self.git.insert(
            worktree,
            crate::git::Info::Changes {
                unreadable: 0,
                branch: branch.into(),
                added: 48,
                removed: 12,
            },
        );
        self.selected = Some(session.id.clone());
        harness.insert(session);
        self.refresh();
        let view = self.current_session.as_mut().expect("staged session");
        view.activity = Activity::Running;
        self.active_turns.insert(view.id.clone());
        self.prepare_sidebar();
    }
}

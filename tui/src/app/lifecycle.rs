use super::*;

impl App {
    pub fn new() -> Self {
        Self {
            theme: Theme::dark(),
            toast: None,
            sel_send: None,
            arg_models: Vec::new(),
            arg_groups: Vec::new(),
            arg_groups_missing: Vec::new(),
            arg_sessions: Vec::new(),
            arg_worktrees: Vec::new(),
            arg_worktrees_fetched: false,
            mouse: true,
            mouse_capture: None,
            keys: Keymap::from_json(None),
            vim: false,
            edit_mode: EditMode::Insert,
            vim_command: None,
            nvim: None,
            nvim_preference: "ask".into(),
            pending_viewer: None,
            edited: None,
            nvim_request: None,
            lines: Vec::new(),
            stream: String::new(),
            thinking: String::new(),
            input: Vec::new(),
            cursor: 0,
            pastes: Vec::new(),
            next_paste: 1,
            images: Vec::new(),
            next_image: 1,
            prompt_history: Vec::new(),
            stashed_drafts: Vec::new(),
            history_nav: None,
            history_draft: None,
            popup: None,
            picker: None,
            viewer: None,
            chat_area: Rect::default(),
            input_area: Rect::default(),
            paste_hover: None,
            paste_preview_area: Rect::default(),
            todos_fold_area: Rect::default(),
            todos_fold_hover: false,
            effort_area: Rect::default(),
            picker_area: Rect::default(),
            picker_rows: Vec::new(),
            hygiene_keep: None,
            storage_keep: None,
            popup_area: Rect::default(),
            jump_area: Rect::default(),
            prompt_header: None,
            scroll_back: 0,
            last_visual_total: 0,
            unread_rows: 0,
            focus: false,
            busy: false,
            running_tools: std::collections::HashSet::new(),
            tool_args: std::collections::HashMap::new(),
            think_frame: 0,
            chat_roomy: false,
            full_access: None,
            full_access_buttons: Vec::new(),
            prompt_id: 0,
            git_dirty: false,
            git_ahead: false,
            git_sig: None,
            commit_turn_sig: None,
            commit_judged_sig: None,
            rule_label_areas: Vec::new(),
            btw_id: None,
            btw_title: None,
            vim_override: None,
            assistant_replies: Vec::new(),
            reply_seq: 0,
            turn_reply_mark: 0,
            timestamps: false,
            density: 1,
            statusline: None,
            multiline_enter: false,
            serve_cwd: None,
            file_index: None,
            chat_rows: Vec::new(),
            chat_scroll_offset: 0,
            chat_inner_w: 0,
            task_logs: std::collections::HashMap::new(),
            background_progress: std::collections::HashMap::new(),
            task_log_open: Vec::new(),
            task_log_expanded_keys: Vec::new(),
            task_log_areas: Vec::new(),
            sel_anchor_pos: None,
            sel_end_pos: None,
            input_sel: None,
            input_dragging: false,
            input_last_click: None,
            chat_last_click: None,
            current_prompt: None,
            local_queue: Vec::new(),
            steering: std::collections::HashMap::new(),
            deferred: Vec::new(),
            cut_prompt: None,
            queue_manage: false,
            queue_sel: 0,
            todo_sel: 0,
            todo_review: Vec::new(),
            choices: None,
            choices_collapsed: false,
            choice_rows: Vec::new(),
            todos: Vec::new(),
            working_todo: None,
            notes_loaded: false,
            notes_home: None,
            todo_manage: false,
            todo_persist: true,
            todo_panel_hinted: false,
            someday_items: Vec::new(),
            todo_panel_area: Rect::default(),
            manage_area: Rect::default(),
            todo_buttons: Vec::new(),
            problems: Vec::new(),
            problems_manage: false,
            problems_sel: 0,
            problems_rows: Vec::new(),
            problems_fill_buttons: Vec::new(),
            problems_area: Rect::default(),
            background_items: BTreeMap::new(),
            background_manage: false,
            background_sel: 0,
            background_scroll: 0,
            background_page: 0,
            background_buttons: Vec::new(),
            background_rows: Vec::new(),
            background_running_area: Rect::default(),
            background_filter: BgFilter::All,
            background_all_dirs: false,
            background_live: BTreeSet::new(),
            background_finished: BTreeSet::new(),
            background_reconcile_pending: BTreeSet::new(),
            background_reconcile_inflight: BTreeSet::new(),
            background_ride_uids: BTreeSet::new(),
            background_retry: None,
            background_retry_attempts: 0,
            background_wait_prompt: false,
            background_reconcile_line: None,
            background_user_prompted: false,
            background_reconcile_id: None,
            history_area: Rect::default(),
            start_picker: std::env::var_os("TANGO_PICK_SESSION").is_some(),
            snapshot_asked: false,
            turn_started: None,
            turn_secs: std::collections::HashMap::new(),
            last_tps: None,
            folded_turns: std::collections::HashSet::new(),
            open_runs: std::collections::HashSet::new(),
            open_turn: None,
            closed_runs: std::collections::HashSet::new(),
            turn_chars: 0,
            last_output: None,
            last_kind: None,
            last_retry: None,
            sweep_pos: 0,
            sweep_frame: 0,
            session_full: String::new(),
            serve_branch: String::new(),
            session_name: String::new(),
            session_alias: String::new(),
            session_aliases: std::collections::HashMap::new(),
            nav_back: Vec::new(),
            nav_forward: Vec::new(),
            session_id_area: Rect::default(),
            model_area: Rect::default(),
            mode_area: Rect::default(),
            hint_buttons: Vec::new(),
            modal_rect: None,
            user_bubble: true,
            bubble_fill: false,
            animations: true,
            ascii: false,
            perm_scroll: 0,
            perm_wrap_w: 76,
            perm_area: Rect::default(),
            ack_area: Rect::default(),
            editlast_armed: false,
            todo_clear_armed: 0,
            exit_armed: None,
            prompt_menu: None,
            prompt_menu_at: (0, 0),
            prompt_menu_area: Rect::default(),
            prompt_menu_buttons: Vec::new(),
            prompt_menu_sel: 0,
            edit_target_head: None,
            prompt_timeline_action: PromptTimelineAction::Edit,
            queue_auto_append: false,
            ime_restore: None,
            queue_buttons: Vec::new(),
            queue_area: Rect::default(),
            note_area: Rect::default(),
            input_note: None,
            plan_mode: false,
            flow_on: false,
            flow_auto: false,
            flow_model: false,
            discuss_on: false,
            discuss_model_before: None,
            discuss_effort_before: None,
            discuss_draft: None,
            goal_text: None,
            pending: Vec::new(),
            permission: None,
            secret: None,
            model: "…".into(),
            model_home: String::new(),
            model_group: None,
            last_one_shot_model: String::new(),
            model_flash_until: None,
            effort: "off".into(),
            // until serve says what the model takes (hello): the commonest levels
            efforts: ["low", "medium", "high"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            effort_memory: std::collections::HashMap::new(),
            language: crate::lang::Language::Auto,
            language_pinned: false,
            mode: String::new(),
            session: String::new(),
            cost: 0.0,
            cost_cny: None,
            cost_priced: true,
            cny_rate: 6.66,
            turn_cost_usd: 0.0,
            turn_cost_cny: None,
            context_tokens: 0,
            context_window: 0,
            quit: false,
            respawn: None,
            discard_on_exit: None,
            restart: None,
            session_holds_content: false,
            prompt_sent: false,
            session_pick: None,
            transfer_full: false,
            transfer_run: false,
            cwds_cache: Vec::new(),
            err: None,
            fatal_exit: None,
        }
    }

    pub fn mode(&self) -> &str {
        &self.mode
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub(super) fn display_model(&mut self, id: String) {
        if self.model != id {
            self.last_tps = None;
            self.model = id;
        }
    }

    pub(super) fn tps_text(&self) -> String {
        self.last_tps
            .map(|v| format!("{v:.1} tok/s"))
            .unwrap_or_default()
    }

    pub fn mouse_enabled(&self) -> bool {
        self.mouse
    }

    /// What to report to the terminal over OSC 7501 (see status.rs). A permission dialog
    /// opens mid-turn, so it outranks busy; a collapsed ?choice panel leaves a plain input box.
    pub fn program_status(&self) -> crate::status::ProgramStatus {
        use crate::status::ProgramStatus;
        if self.permission.is_some() || self.secret.is_some() {
            ProgramStatus::BlockedPermission
        } else if self.busy {
            ProgramStatus::Working
        } else if self.choices.is_some() && !self.choices_collapsed {
            ProgramStatus::BlockedQuestion
        } else {
            ProgramStatus::Idle
        }
    }

    pub(super) fn context_tone(&self) -> Tone {
        if self.context_window == 0 {
            return Tone::Muted;
        }
        let percent = self.context_tokens.saturating_mul(100) / self.context_window;
        if percent >= 80 {
            Tone::Error
        } else if percent >= 60 {
            Tone::Warning
        } else {
            Tone::Success
        }
    }

    pub(super) fn token_count(count: u64) -> String {
        if count >= 1000 {
            format!("{:.1}k", count as f64 / 1000.0)
        } else {
            count.to_string()
        }
    }
}

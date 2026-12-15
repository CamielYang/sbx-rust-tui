//! Application state and the small, shared operations around it. Feature
//! workflows live in child modules; they can still reach `App`'s private
//! fields, so no getter churn is needed to split them out.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratcn::runtime::{FocusState, ModalState};
use ratcn::{InputState, Toast, ToasterState};

mod actions;
mod commands;
mod dialogs;
mod form;
mod policy;
mod ports;
mod ports_flow;
mod sandbox;
mod secret_env;
mod secret_form;
mod secrets;
mod service_catalog;
#[cfg(test)]
pub(crate) mod test_support;
mod workers;
mod workspace;

use self::policy::Setup as PolicySetup;

pub use self::actions::PendingAction;
pub use self::commands::PendingCommand;
pub use self::form::{Form, FormField, WorkspaceMode};
pub use self::policy::{NetworkPolicy, POLICY_DIALOG, StartupCheck, check_startup};
pub use self::ports::{PortField, PortForm, PortMapping, PortsView};
pub use self::sandbox::{
    HostMount, MountMode, Sandbox, SandboxDetails, fetch_sandboxes, inspect_sandbox,
};
// `GLOBAL_SCOPE` and `fetch_secrets` are public entry points for callers that
// don't cache sandboxes; the dashboard itself uses the cached variant.
#[allow(unused_imports)]
pub use self::secret_form::{
    CustomSecretForm, GLOBAL_SCOPE, SERVICES, SecretForm, is_global_scope,
};
#[allow(unused_imports)]
pub use self::secrets::{Secret, SecretId, fetch_secrets, fetch_secrets_for};
pub use self::service_catalog::service_info;
pub use self::workspace::{WORKSPACE_PARENT, WorkspacePicker};

pub const AGENTS: &[&str] = &[
    "claude",
    "codex",
    "copilot",
    "cursor",
    "devin",
    "docker-agent",
    "droid",
    "kiro",
    "opencode",
    "shell",
];

/// Stable ids for the ratcn modal layers.
pub const CREATE_DIALOG: &str = "create-dialog";
pub const INFO_DIALOG: &str = "info-dialog";
pub const CONFIRM_DIALOG: &str = "confirm-dialog";
pub const PORTS_DIALOG: &str = "ports-dialog";
pub const WORKSPACE_DIALOG: &str = "workspace-dialog";
pub const SET_SECRET_DIALOG: &str = "set-secret-dialog";
pub const SET_CUSTOM_SECRET_DIALOG: &str = "set-custom-secret-dialog";

/// Stable id for the tab row, used as a focus target when the visible tab changes.
pub const TAB_ROW: &str = "tab-row";

/// The dashboard's top-level tabs. The tab row owns the choice; each tab
/// decides which body section is visible below it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DashboardTab {
    #[default]
    Sandboxes,
    Secrets,
}

/// How often the dashboard re-reads `sbx ls` to keep running-state dots fresh.
pub const STATUS_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// How often an open Info dialog re-collects live guest metrics.
pub const INFO_REFRESH_INTERVAL: Duration = Duration::from_secs(10);

/// Which screen the app is logically on. Derived from the ratcn modal stack,
/// kept as a convenience for status text and tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// First-run network policy choice, before the dashboard is usable.
    PolicySetup,
    Normal,
    Wizard,
    Info,
    Confirm,
    Ports,
    /// The folder picker sits above the create wizard.
    Workspace,
    SetSecret,
    SetCustomSecret,
}

pub struct App {
    /// Present only while the first-run policy dialog is open.
    policy_setup: Option<PolicySetup>,
    tab: DashboardTab,
    sandboxes: Vec<Sandbox>,
    secrets: Vec<Secret>,
    /// The row the list cursor is on. Hover and arrow keys move it; the
    /// Actions pane follows `selected`, which a click commits.
    cursor: usize,
    selected: usize,
    list_offset: usize,
    focus: FocusState,
    modals: ModalState,
    form: Form,
    info: Option<SandboxDetails>,
    /// A secret row shown in the same Info dialog as sandbox details.
    secret_info: Option<Secret>,
    info_refresh: Option<workers::InfoRefresh>,
    /// Short-lived CLI jobs whose results are picked up in the event loop.
    jobs: workers::Jobs,
    ports: Option<PortsView>,
    /// Bumped on every port load so a late result cannot fill a reopened dialog.
    ports_token: u64,
    port_form: PortForm,
    workspace_picker: Option<WorkspacePicker>,
    secret_form: Option<SecretForm>,
    custom_secret_form: Option<CustomSecretForm>,
    pending_action: Option<PendingAction>,
    /// Env keys this session has written into each sandbox's persistent file,
    /// so a later sync can also remove exports for deleted custom secrets.
    managed_env_keys: HashMap<String, Vec<String>>,
    pending_external: Option<PendingCommand>,
    creation: Option<workers::Creation>,
    spinner_index: usize,
    toasts: ToasterState<'static>,
    started: Instant,
    should_quit: bool,
    /// In tests, `perform_action` records instead of running `sbx`.
    #[cfg(test)]
    confirmed_for_test: Option<PendingAction>,
    /// In tests, publishing records the command instead of running `sbx`.
    #[cfg(test)]
    published_for_test: Option<String>,
    /// In tests, unpublishing records the command instead of running `sbx`.
    #[cfg(test)]
    unpublished_for_test: Option<String>,
    /// In tests, deleting a secret records the command instead of running `sbx`.
    #[cfg(test)]
    deleted_for_test: Option<String>,
    /// In tests, setting a secret records the command instead of running `sbx`.
    #[cfg(test)]
    set_for_test: Option<String>,
    /// In tests, the `sbx exec` commands that load custom-secret env keys.
    #[cfg(test)]
    custom_env_commands_for_test: Vec<String>,
    /// In tests, the sandboxes asked for an env sync.
    #[cfg(test)]
    env_sync_targets_for_test: Vec<String>,
    /// In tests, the `sbx policy init` command the setup dialog selected.
    #[cfg(test)]
    policy_command_for_test: Option<String>,
    /// In tests, the answer to the "secret already exists" lookup. `None` means
    /// no existing secret, so the usual set flow keeps working unchanged.
    #[cfg(test)]
    secret_exists_for_test: Option<bool>,
    /// In tests, how many secret-list refreshes have been queued.
    #[cfg(test)]
    secret_refreshes_for_test: usize,
}

impl App {
    /// Construct the app without starting any CLI work. The host calls
    /// `require_policy_setup` when needed, then `start` to begin loading.
    pub fn new() -> Self {
        Self {
            policy_setup: None,
            tab: DashboardTab::default(),
            sandboxes: Vec::new(),
            secrets: Vec::new(),
            cursor: 0,
            selected: 0,
            list_offset: 0,
            focus: FocusState::default(),
            modals: ModalState::default(),
            form: Form::new(),
            info: None,
            secret_info: None,
            info_refresh: None,
            jobs: workers::Jobs::new(),
            ports: None,
            ports_token: 0,
            port_form: PortForm::new(),
            workspace_picker: None,
            secret_form: None,
            custom_secret_form: None,
            pending_action: None,
            managed_env_keys: HashMap::new(),
            pending_external: None,
            creation: None,
            spinner_index: 0,
            toasts: ToasterState::new(),
            started: Instant::now(),
            should_quit: false,
            #[cfg(test)]
            confirmed_for_test: None,
            #[cfg(test)]
            published_for_test: None,
            #[cfg(test)]
            unpublished_for_test: None,
            #[cfg(test)]
            deleted_for_test: None,
            #[cfg(test)]
            set_for_test: None,
            #[cfg(test)]
            custom_env_commands_for_test: Vec::new(),
            #[cfg(test)]
            env_sync_targets_for_test: Vec::new(),
            #[cfg(test)]
            policy_command_for_test: None,
            #[cfg(test)]
            secret_exists_for_test: None,
            #[cfg(test)]
            secret_refreshes_for_test: 0,
        }
    }

    /// Begin the dashboard loads. Held until the first-run policy dialog has
    /// been satisfied so `sbx` commands are not issued before setup.
    pub fn start(&mut self) {
        if !self.needs_policy_setup() {
            #[cfg(not(test))]
            self.start_initial_load();
        }
    }

    #[cfg(not(test))]
    fn start_initial_load(&mut self) {
        // The first frame shows an empty dashboard immediately. When the
        // sandbox list lands, it queues the secret inventory for that list so
        // startup never waits on a chain of `sbx` processes.
        self.jobs.spawn(|| workers::JobResult::Sandboxes {
            result: fetch_sandboxes(),
            announce: false,
            then_secrets: true,
        });
    }

    pub fn should_quit(&self) -> bool {
        self.should_quit
    }

    pub fn quit(&mut self) {
        self.should_quit = true;
    }

    /// Logical screen, derived from the modal stack so the two can never
    /// disagree about which layer is active.
    pub fn mode(&self) -> Mode {
        if self.modals.is_open(POLICY_DIALOG) {
            Mode::PolicySetup
        } else if self.modals.is_open(WORKSPACE_DIALOG) {
            Mode::Workspace
        } else if self.modals.is_open(CREATE_DIALOG) {
            Mode::Wizard
        } else if self.modals.is_open(INFO_DIALOG) {
            Mode::Info
        } else if self.modals.is_open(CONFIRM_DIALOG) {
            Mode::Confirm
        } else if self.modals.is_open(PORTS_DIALOG) {
            Mode::Ports
        } else if self.modals.is_open(SET_SECRET_DIALOG) {
            Mode::SetSecret
        } else if self.modals.is_open(SET_CUSTOM_SECRET_DIALOG) {
            Mode::SetCustomSecret
        } else {
            Mode::Normal
        }
    }

    pub fn active_tab(&self) -> DashboardTab {
        self.tab
    }

    /// Switch tabs and park focus on the row, since controls belonging to the
    /// previous tab are no longer declared in the frame.
    pub fn select_tab(&mut self, tab: DashboardTab) {
        self.tab = tab;
        *self.focus_mut() = FocusState::intent([TAB_ROW]);
    }

    /// The action the confirmation dialog is asking about, if one is open.
    pub fn pending_action(&self) -> Option<&PendingAction> {
        self.pending_action.as_ref()
    }

    pub fn focus_ref(&self) -> &FocusState {
        &self.focus
    }

    pub fn focus_mut(&mut self) -> &mut FocusState {
        &mut self.focus
    }

    pub fn modals_ref(&self) -> &ModalState {
        &self.modals
    }

    pub fn form(&self) -> &Form {
        &self.form
    }

    pub fn set_form_state(&mut self, field: FormField, state: InputState) {
        match field {
            FormField::Name => self.form.name = state,
            FormField::RootSize => self.form.root_size = state,
            FormField::DockerSize => self.form.docker_size = state,
            FormField::Cpus => self.form.cpus = state,
            FormField::Memory => self.form.memory = state,
        }
    }

    pub fn set_agent_index(&mut self, index: usize) {
        self.form.set_agent_index(index);
    }

    pub fn set_agent_focus(&mut self, index: usize) {
        self.form.set_agent_focus(index);
    }

    pub fn set_agent_open(&mut self, open: bool) {
        self.form.set_agent_open(open);
    }

    pub fn set_add_workspace(&mut self, enabled: bool) {
        self.form.set_add_workspace(enabled);
    }

    pub fn set_workspace_mode(&mut self, index: usize) {
        self.form.set_workspace_mode(index);
    }

    pub fn info(&self) -> Option<&SandboxDetails> {
        self.info.as_ref()
    }

    /// The secret row the Info dialog is showing, if any.
    pub fn secret_info(&self) -> Option<&Secret> {
        self.secret_info.as_ref()
    }

    pub fn ports(&self) -> Option<&PortsView> {
        self.ports.as_ref()
    }

    pub fn port_form(&self) -> &PortForm {
        &self.port_form
    }

    pub fn workspace_picker(&self) -> Option<&WorkspacePicker> {
        self.workspace_picker.as_ref()
    }

    pub fn secret_form(&self) -> Option<&SecretForm> {
        self.secret_form.as_ref()
    }

    pub fn custom_secret_form(&self) -> Option<&CustomSecretForm> {
        self.custom_secret_form.as_ref()
    }

    pub fn port_invalid(&self, field: PortField) -> bool {
        self.port_form.invalid(field)
    }

    pub fn set_port_state(&mut self, field: PortField, state: InputState) {
        match field {
            PortField::Host => self.port_form.host = state,
            PortField::Sandbox => self.port_form.sandbox = state,
        }
    }

    /// Text of the newest toast. Tests use this to check what the user was
    /// told; the UI itself shows notifications only as toasts.
    #[cfg(test)]
    pub fn message(&self) -> String {
        self.toasts()
            .entries()
            .last()
            .map(|entry| {
                let toast = entry.toast();
                match toast.description() {
                    Some(detail) if !detail.is_empty() => {
                        format!("{}: {detail}", toast.title())
                    }
                    _ => toast.title().to_owned(),
                }
            })
            .unwrap_or_default()
    }

    pub fn now(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn toasts(&self) -> &ToasterState<'static> {
        &self.toasts
    }

    pub fn prune_toasts(&mut self, now: Duration) -> bool {
        self.toasts.prune_expired(now)
    }

    fn notify(&mut self, toast: Toast<'static>, detail: Option<String>) {
        let toast = match detail {
            Some(detail) if !detail.is_empty() => toast.with_description(detail),
            _ => toast,
        };
        let now = self.now();
        self.toasts.push(toast, now);
    }

    pub fn notify_info(&mut self, title: impl Into<String>, detail: Option<String>) {
        self.notify(Toast::info(title.into()), detail);
    }

    pub fn notify_success(&mut self, title: impl Into<String>, detail: Option<String>) {
        self.notify(Toast::success(title.into()), detail);
    }

    pub fn notify_error(&mut self, title: impl Into<String>, detail: impl Into<String>) {
        let detail = detail.into();
        self.notify(Toast::error(title.into()), Some(detail));
    }

    /// Taken by the event loop when an Exec button was clicked. The terminal
    /// is suspended before the returned command is run.
    pub fn take_external_command(&mut self) -> Option<PendingCommand> {
        self.pending_external.take()
    }

    pub fn sandboxes(&self) -> &[Sandbox] {
        &self.sandboxes
    }

    pub fn secrets(&self) -> &[Secret] {
        &self.secrets
    }

    /// The row the list cursor is on. Kept apart from the selected sandbox so
    /// hovering a row does not silently retarget the Actions pane.
    pub fn focused_name(&self) -> Option<String> {
        self.sandboxes.get(self.cursor).map(|s| s.name.clone())
    }

    pub fn selected_name(&self) -> Option<String> {
        self.sandboxes.get(self.selected).map(|s| s.name.clone())
    }

    pub fn selected_sandbox(&self) -> Option<&Sandbox> {
        self.sandboxes.get(self.selected)
    }

    pub fn list_offset(&self) -> usize {
        self.list_offset
    }

    pub fn set_list_offset(&mut self, offset: usize) {
        self.list_offset = offset.min(self.sandboxes.len().saturating_sub(1));
    }

    /// Move the cursor (and the visible window) without changing which sandbox
    /// the Actions pane acts on. Keyboard navigation and hover use this.
    pub fn focus_list_item(&mut self, name: &str, offset: usize) {
        if let Some(index) = self.sandboxes.iter().position(|s| s.name == name) {
            self.cursor = index;
        }
        self.set_list_offset(offset);
    }

    /// Commit a sandbox as the target of the Actions pane and put keyboard
    /// focus on the list so Tab continues into those actions.
    pub fn focus_sandbox(&mut self, name: &str) {
        self.select_named(name);
        *self.focus_mut() = FocusState::intent(["sandbox-list"]);
    }

    pub fn select_named(&mut self, name: &str) {
        if let Some(index) = self.sandboxes.iter().position(|s| s.name == name) {
            self.selected = index;
            self.cursor = index;
        }
    }

    /// Keys that are not claimed by a ratcn component still act as global
    /// shortcuts. Creation is modal: only Ctrl+C gets through.
    pub fn handle_global_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        if self.is_creating() || self.mode() != Mode::Normal {
            return;
        }
        // These shortcuts belong to the sandbox tab; the Secrets tab uses its
        // own buttons instead.
        if self.active_tab() != DashboardTab::Sandboxes {
            return;
        }

        match key.code {
            KeyCode::Esc => self.quit(),
            KeyCode::Char('r') | KeyCode::Char('R') => self.request_sandbox_refresh(),
            KeyCode::Char('n') | KeyCode::Char('N') => self.open_wizard(),
            KeyCode::Char('s') | KeyCode::Char('S') => self.toggle_selected(),
            KeyCode::Char('x') | KeyCode::Char('X') => self.exec_selected(),
            KeyCode::Char('d') | KeyCode::Char('D') => self.remove_selected(),
            KeyCode::Char('i') | KeyCode::Char('I') => self.open_selected_info(),
            KeyCode::Char('p') | KeyCode::Char('P') => self.open_ports_selected(),
            _ => {}
        }
    }

    /// A button/shortcut refresh gives immediate feedback; the success (or
    /// failure) toast comes from the worker result, not from this call.
    pub fn request_sandbox_refresh(&mut self) {
        self.refresh_sandboxes_announced();
        self.notify_info("Refreshing sandboxes...", None);
    }

    pub fn request_secret_refresh(&mut self) {
        self.refresh_secrets_announced();
        self.notify_info("Refreshing secrets...", None);
    }

    /// Queue a sandbox listing. The CLI runs on a worker thread; the event
    /// loop keeps handling input while it is in flight.
    pub fn refresh_sandboxes(&mut self) {
        self.refresh_sandboxes_inner(false);
    }

    pub(super) fn refresh_sandboxes_announced(&mut self) {
        self.refresh_sandboxes_inner(true);
    }

    fn refresh_sandboxes_inner(&mut self, announce: bool) {
        self.jobs.spawn(move || workers::JobResult::Sandboxes {
            result: fetch_sandboxes(),
            announce,
            then_secrets: false,
        });
    }

    pub fn refresh_secrets(&mut self) {
        self.refresh_secrets_announced_inner(false);
    }

    pub(super) fn refresh_secrets_announced(&mut self) {
        self.refresh_secrets_announced_inner(true);
    }

    fn refresh_secrets_announced_inner(&mut self, announce: bool) {
        #[cfg(test)]
        {
            self.secret_refreshes_for_test += 1;
        }
        let sandboxes = self.sandboxes.clone();
        self.jobs.spawn(move || workers::JobResult::Secrets {
            result: fetch_secrets_for(&sandboxes),
            announce,
        });
    }

    /// Queue a fresh `sbx secret ls` for one sandbox and write every custom
    /// secret placeholder to its persistent env file. A running sandbox is
    /// sourced immediately; a stopped one only needs the file for next start.
    pub fn sync_sandbox_env(&mut self, sandbox: &str, running: bool) {
        #[cfg(test)]
        {
            let _ = running;
            self.env_sync_targets_for_test.push(sandbox.to_owned());
        }
        #[cfg(not(test))]
        {
            let name = sandbox.to_owned();
            let previous = self
                .managed_env_keys
                .get(&name)
                .cloned()
                .unwrap_or_default();
            self.jobs
                .spawn(move || secret_env::sync_job(name, previous, running));
        }
    }

    /// Sandboxes that are already active get the current placeholders without
    /// a restart. Called on startup and after secret changes.
    pub fn sync_running_sandbox_envs(&mut self) {
        let targets: Vec<(String, bool)> = self
            .sandboxes
            .iter()
            .filter(|sandbox| sandbox.is_running())
            .map(|sandbox| (sandbox.name.clone(), true))
            .collect();
        for (name, running) in targets {
            self.sync_sandbox_env(&name, running);
        }
    }

    #[cfg(test)]
    fn record_custom_env_commands(&mut self, commands: &[String]) {
        self.custom_env_commands_for_test
            .extend(commands.iter().cloned());
    }

    /// A row's Delete button only asks for confirmation; the CLI runs once the
    /// dialog is confirmed.
    pub fn delete_secret(&mut self, name: &str, scope: &str) {
        self.request_action(PendingAction::DeleteSecret(
            name.to_owned(),
            scope.to_owned(),
        ));
    }

    /// The row's scope is the sandbox name; `(global)` secrets omit `--sandbox`.
    /// `-f` skips the CLI's own prompt, which cannot be answered while the TUI
    /// owns the terminal.
    fn delete_secret_command(name: &str, scope: &str) -> PendingCommand {
        let mut args = vec!["secrets", "rm", name];
        let scoped = (!is_global_scope(scope)).then_some(["--sandbox", scope]);
        if let Some([flag, value]) = scoped.as_ref() {
            args.push(flag);
            args.push(value);
        }
        args.push("-f");
        PendingCommand::new("sbx", &args)
    }

    /// Run a confirmed deletion, then refresh the table the row came from.
    #[cfg_attr(test, allow(dead_code))]
    fn delete_secret_now(&mut self, name: &str, scope: &str) {
        let pending = Self::delete_secret_command(name, scope);

        #[cfg(test)]
        {
            self.deleted_for_test = Some(pending.preview());
        }

        #[cfg(not(test))]
        {
            let deleted = name.to_owned();
            self.notify_info(format!("Deleting secret '{name}'..."), None);
            self.jobs.spawn(move || workers::JobResult::SecretDelete {
                name: deleted,
                result: pending.run(),
            });
        }
    }

    /// Periodic tick: keep running-state dots (and an open Info modal's status
    /// line) current without re-running the in-guest metrics commands.
    pub fn refresh_statuses(&mut self) {
        self.refresh_sandboxes();
    }

    pub(super) fn apply_statuses(&mut self, sandboxes: Vec<Sandbox>) {
        if let Some(info) = self.info.as_mut()
            && let Some(fresh) = sandboxes.iter().find(|sandbox| sandbox.name == info.name)
        {
            info.status = fresh.status.clone();
        }
        self.sandboxes = sandboxes;
        let last = self.sandboxes.len().saturating_sub(1);
        self.cursor = self.cursor.min(last);
        self.selected = self.selected.min(last);
        self.list_offset = self.list_offset.min(last);
    }
}

#[cfg(test)]
mod tests;

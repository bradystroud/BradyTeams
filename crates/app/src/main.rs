#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod account_session;
mod active_appearance;
mod active_locale;
mod agent_direct;
pub mod agents;
#[cfg(target_os = "macos")]
mod app_menu;
pub mod call;
mod fork_features;
mod i18n;
mod inline_video;
#[cfg(test)]
mod layout_guard;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux_browser;
#[cfg(target_os = "linux")]
mod linux_install;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux_park;
mod linux_update;
#[cfg(any(target_os = "macos", test))]
mod mac_terminate;
#[cfg(target_os = "macos")]
mod mac_vibrancy;
mod main_window;
mod mermaid;
mod message_layout;
pub mod notify;
mod quit;
mod reopen_view;
mod settings;
mod sign_out;
mod tenant_profile;
mod video_player;
mod views;
#[cfg(target_os = "macos")]
mod webkit_store;
mod window_corners;
mod window_placement;

pub use state::*;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use store::Store;

use crate::app_state::AppState;
use crate::call::remote_command::{
    ADMIT_ALL_FLAG, CALL_AUTOMATION_BUILD, CALL_AUTOMATION_FLAG, CALL_FLAG, HANG_UP_FLAG,
    JOIN_FLAG, RemoteCommand, UNMUTE_FLAG,
};
use account_session::AccountSession;
pub use app_base::updater;
use views::shell::{AppShell, OpenTarget, Startup, bind_keys};

const LINUX_APP_ID: &str = "rusty-teams";
const VERSION_MARKER: &str = concat!("teams-build:", env!("TEAMS_BUILD_VERSION"));
const HTTP_USER_AGENT: &str = "teams-linux";
const WINDOW_WIDTH: f32 = 1240.;
const WINDOW_HEIGHT: f32 = 820.;
const WINDOW_MIN_WIDTH: f32 = 640.;
const WINDOW_MIN_HEIGHT: f32 = 480.;
const ENDPOINT_UNREGISTER_TIMEOUT: Duration = Duration::from_millis(800);
const SINGLE_INSTANCE_NAME: &str = "rusty-teams";

#[derive(Default)]
struct Arguments {
    demo: bool,
    /// Demo fixtures without work-only Teams/channel chrome (ADR 0031).
    demo_personal: bool,
    /// Live personal Teams Free path (`teams.live.com`).
    personal: bool,
    account: Option<String>,
    read_only: bool,
    database: Option<PathBuf>,
    endpoint: Option<String>,
    open_target: Option<OpenTarget>,
    switcher_query: Option<String>,
    composer_text: Option<String>,
    reply_to_last: bool,
    channels_tab: bool,
    autostart: bool,
    demo_sync: Option<Duration>,
    remote_command: Option<RemoteCommand>,
    call_automation: bool,
    refused_org: Option<String>,
    /// Tenant id or name of the org to open, saved as this account's open org.
    org: Option<String>,
    /// `--scheme <id>`: a color scheme for this run only, e.g. `native`.
    scheme: Option<&'static theme::ColorScheme>,
    /// `--theme <light|dark|system|contrast>`: a theme for this run only.
    theme: Option<appearance::ThemeChoice>,
}

fn parse_arguments(input: impl IntoIterator<Item = String>) -> Result<Arguments, String> {
    let mut arguments = Arguments::default();
    let mut input = input.into_iter();
    while let Some(flag) = input.next() {
        if let Some(name) = flag
            .strip_prefix(store::account::ACCOUNT_FLAG)
            .and_then(|rest| rest.strip_prefix('='))
        {
            arguments.account = Some(name.to_owned());
            continue;
        }
        match flag.as_str() {
            "--demo" => arguments.demo = true,
            "--demo-personal" => {
                arguments.demo = true;
                arguments.demo_personal = true;
            }
            "--personal" => arguments.personal = true,
            store::account::ACCOUNT_FLAG => {
                arguments.account = Some(input.next().unwrap_or_default())
            }
            diagnostics::DEBUG_LOG_FLAG => {}
            "--read-only" => arguments.read_only = true,
            "--switcher" => {
                arguments.switcher_query.get_or_insert_with(String::new);
            }
            "--query" => arguments.switcher_query = input.next(),
            "--type" => arguments.composer_text = input.next(),
            "--reply-last" => arguments.reply_to_last = true,
            "--channels-tab" => arguments.channels_tab = true,
            autostart::AUTOSTART_FLAG => arguments.autostart = true,
            "--demo-sync" => {
                arguments.demo_sync = input
                    .next()
                    .and_then(|value| value.parse().ok())
                    .map(Duration::from_secs_f32)
            }
            CALL_AUTOMATION_FLAG if CALL_AUTOMATION_BUILD => arguments.call_automation = true,
            JOIN_FLAG => arguments.remote_command = input.next().map(RemoteCommand::Join),
            HANG_UP_FLAG => arguments.remote_command = Some(RemoteCommand::HangUp),
            ADMIT_ALL_FLAG => arguments.remote_command = Some(RemoteCommand::AdmitAll),
            UNMUTE_FLAG => arguments.remote_command = Some(RemoteCommand::Unmute),
            CALL_FLAG => {
                arguments.remote_command =
                    input.next().and_then(|text| RemoteCommand::decode(&text))
            }
            "--database" => arguments.database = input.next().map(PathBuf::from),
            "--endpoint" => arguments.endpoint = input.next(),
            "--open" => {
                arguments.open_target = input
                    .next()
                    .and_then(|value| value.parse().ok())
                    .map(OpenTarget::Chat)
            }
            app_base::orgs::OPEN_CONVERSATION_FLAG => {
                arguments.open_target = input.next().map(OpenTarget::Conversation)
            }
            app_base::orgs::REFUSED_ORG_FLAG => arguments.refused_org = input.next(),
            app_base::orgs::ORG_FLAG => {
                arguments.org = input.next().filter(|org| !org.trim().is_empty())
            }
            "--scheme" => {
                let id = input.next().unwrap_or_default();
                arguments.scheme =
                    Some(theme::scheme_by_id(&id).ok_or_else(|| format!("unknown scheme {id:?}"))?);
            }
            "--theme" => {
                let key = input.next().unwrap_or_default();
                let choice = match key.as_str() {
                    "system" => Some(appearance::ThemeChoice::FollowOperatingSystem),
                    key => appearance::ThemeChoice::from_key(key),
                };
                arguments.theme = Some(choice.ok_or_else(|| format!("unknown theme {key:?}"))?);
            }
            "--open-channel" => {
                arguments.open_target = input
                    .next()
                    .and_then(|value| value.parse().ok())
                    .map(OpenTarget::Channel)
            }
            _ => return Err(format!("unknown argument {flag:?}")),
        }
    }
    Ok(arguments)
}

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

fn data_path(name: &str) -> PathBuf {
    store::account::process()
        .data_local_dir()
        .map(|folder| folder.join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn main_window_options(store: &Store, cx: &App) -> WindowOptions {
    let min_size = size(px(WINDOW_MIN_WIDTH), px(WINDOW_MIN_HEIGHT));
    let mut options = views::title_bar::main_window_options();
    window_placement::apply_main_window_placement(
        &mut options,
        store,
        size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)),
        min_size,
        cx,
    );
    options.window_min_size = Some(min_size);
    options.app_id = Some(
        ::store::account::process()
            .scoped(LINUX_APP_ID)
            .into_owned(),
    );
    if let Some(titlebar) = options.titlebar.as_mut() {
        titlebar.title = Some(app_base::app_name().into());
    }
    options
}

fn main() {
    video_player::prepare_locale();
    // Hidden mode of the Markdown preview: render one diagram and exit, before any app setup.
    let mut raw = std::env::args().skip(1);
    if raw.next().as_deref() == Some(mermaid::RENDER_FLAG) {
        mermaid::run_child(raw.next().as_deref() == Some(mermaid::DARK_ARGUMENT));
    }
    let arguments = match parse_arguments(std::env::args().skip(1)) {
        Ok(arguments) => arguments,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    if let Some(account) = &arguments.account
        && let Err(error) = store::account::select(account)
    {
        eprintln!("{error}");
        std::process::exit(2);
    }
    let folder_move = (!arguments.demo
        && arguments.database.is_none()
        && std::env::var_os(updater::RELAUNCH_ENV).is_none()
        && !single_instance::is_running(&store::account::process().scoped(SINGLE_INSTANCE_NAME)))
    .then(|| store::account::process().move_legacy_folders());
    if arguments.call_automation {
        call::remote_command::allow_call_automation();
    }
    session::ensure_crypto_provider();
    app_base::version::set_build_version(VERSION_MARKER.trim_start_matches("teams-build:"));
    if let Some(key) = option_env!("TEAMS_RELEASE_PUBLIC_KEY").filter(|key| !key.is_empty()) {
        if let Err(error) = app_base::release_signature::set_public_keys(key) {
            log::error!("release public key unusable, updates stay off: {error}");
        }
    } else {
        log::info!("no release verification key: updates open the release page only");
    }
    if let Some(tag) = option_env!("TEAMS_RELEASE_TAG") {
        app_base::version::set_release_tag(tag);
    }
    crash_log::install(
        app_base::support::crash_log_path().unwrap_or_else(|| data_path(crash_log::CRASH_LOG_FILE)),
    );
    app_base::native_dumps::install(
        data_path("native-dumps"),
        app_base::support::crash_log_path().unwrap_or_else(|| data_path(crash_log::CRASH_LOG_FILE)),
    );
    diagnostics::install(
        app_base::support::diagnostics_log_path()
            .unwrap_or_else(|| data_path(diagnostics::DIAGNOSTICS_FILE)),
    );
    let _ = diagnostics::enable_from_override();
    if let Some(Err(error)) = folder_move {
        diagnostics::record(format!("data folder: {error}"));
    }
    store::report_slow_locks_to(|message| diagnostics::record(message));
    #[cfg(target_os = "linux")]
    app_base::linux_fonts::hide_system_color_emoji();
    let account = store::account::process().clone();
    let mut sign_out_notice = None;
    if !arguments.demo && arguments.database.is_none() {
        let relaunch_value = std::env::var(updater::RELAUNCH_ENV).ok();
        if let Some(value) = &relaunch_value {
            updater::wait_for_previous_exit(value);
        }
        let relaunched = relaunch_value.is_some();
        // A running instance of the account switches to the org instead.
        let command = arguments
            .remote_command
            .clone()
            .or_else(|| arguments.org.clone().map(RemoteCommand::Org))
            .as_ref()
            .map(RemoteCommand::encode)
            .unwrap_or_default();
        if single_instance::claim(
            &store::account::process().scoped(SINGLE_INSTANCE_NAME),
            relaunched,
            &command,
        ) == single_instance::Claim::Forwarded
        {
            return;
        }
        sign_out_notice = sign_out::finish_pending(&account);
        #[cfg(target_os = "macos")]
        webkit_store::remove_earlier_stores();
    }
    #[cfg(any(windows, target_os = "linux"))]
    updater::clean_up_old_binary();
    let mut session = AccountSession::open(account, &arguments);
    let store = session.store.clone();
    let mut tenant_profile = tenant_profile::TenantProfile::open(arguments.demo, session.org());
    tenant_profile.adopt_saved_scheme(&store);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(value) = tenant_profile
        .rule()
        .and_then(|rule| rule.sign_in_browser.as_deref())
    {
        browser::SignInBrowser::use_for_this_process(browser::SignInBrowser::from_rule_value(
            value,
        ));
    }
    let stored_diag = store
        .meta(diagnostics::DIAGNOSTICS_SETTING_KEY)
        .ok()
        .flatten();
    diagnostics::load_enabled_from_store(stored_diag.as_deref());
    let ui_locale = app_base::ui_locale::effective_locale(app_base::ui_locale::load(&store));
    app_base::ui_locale::apply_locale(ui_locale);
    let call_reports = app_call_model::report::load_enabled(&store);
    app_base::support::record_startup_client_line(
        env!("CARGO_PKG_VERSION"),
        ui_locale,
        crate::data::me(&store).is_some(),
        call_reports,
    );
    let user_input = user_activity::UserInput::new();
    #[cfg(windows)]
    session.start(
        &arguments,
        &user_input,
        format!(
            "{} - {}",
            app_base::app_name(),
            app_base::ui_locale::tr("auth.sign_in")
        ),
    );
    #[cfg(not(windows))]
    session.start(&arguments, &user_input);
    let mode = session.mode;
    let presence = session.presence();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let browser = session.browser();

    #[cfg(target_os = "linux")]
    let browser_on_exit = browser.clone();
    let startup_zoom = tenant_profile.appearance(appearance::load(&store)).zoom;
    let platform = zoom::wrap(
        gpui_kit::platform::current_platform(false),
        startup_zoom,
        ::store::account::process()
            .scoped(LINUX_APP_ID)
            .into_owned(),
    );
    let mut application = Application::with_platform(platform);
    if let Ok(http_client) = reqwest_client::ReqwestClient::user_agent(HTTP_USER_AGENT) {
        application = application.with_http_client(Arc::new(http_client));
    }
    // A Dock click with no window open reopens the main window closed into the tray.
    // GPUI runs this callback outside an update, so `show`'s deferred work would wait
    // for the next unrelated update. A spawned task runs it in its own update.
    #[cfg(target_os = "macos")]
    application.on_reopen(|cx| {
        cx.spawn(async |cx| cx.update(main_window::show)).detach();
    });

    // The Dock menu's Quit, a `quit` Apple Event and log out ask or hang up like Cmd+Q.
    #[cfg(target_os = "macos")]
    mac_terminate::install();

    application
        .with_assets(app_base::assets::AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            #[cfg(target_os = "macos")]
            let browser_on_quit = browser.clone();
            cx.on_app_quit(move |cx| {
                // The process ends after this: a call report still waiting for its
                // diagnostics or for the writer task is written now, or it is lost.
                if let Some(state) = cx.try_global::<crate::app_state::AppHandle>() {
                    let state = state.0.clone();
                    state.update(cx, |state, _| state.write_call_reports_on_quit());
                }
                // On macOS `run` never returns (NSApp terminates the process), so the
                // cleanup after it never runs. Stop the managed Chrome here instead.
                #[cfg(target_os = "macos")]
                if let Some(browser) = &browser_on_quit {
                    browser.stop();
                }
                updater::exit_after_grace();
                async {}
            })
            .detach();
            theme::load_fonts(cx);
            tenant_profile::install(tenant_profile, cx);
            active_appearance::install(&store, cx);
            active_appearance::override_for_session(arguments.scheme, arguments.theme, cx);
            message_layout::install(&store, cx);
            fork_features::install(&store, cx);
            #[cfg(target_os = "linux")]
            if !mode.demo {
                active_appearance::show_app_icon_on_desktop(cx);
            }
            // Linux desktops round their windows; the frame here is drawn by the app.
            #[cfg(target_os = "linux")]
            cx.set_global(gpui_kit::component::WindowCornerRadius(px(
                window_corners::window_corner_radius(),
            )));
            // Window buttons draw their glyphs at the icon theme's weight, read in the background.
            #[cfg(target_os = "linux")]
            gpui_kit::component::preload_window_controls();
            active_locale::install(&store, cx);
            theme::apply(cx);
            #[cfg(target_os = "macos")]
            app_menu::bind_keys(cx);
            bind_keys(cx);
            let mut events = None;
            let state = cx.new(|_| {
                let mut state = AppState::new(store, mode);
                state.start_on_channels = arguments.channels_tab;
                state.refused_org = arguments.refused_org.clone();
                events = session.connect(&mut state);
                state
            });
            if let Some(key) = sign_out_notice {
                state.update(cx, |state, cx| {
                    state.raise_notice(app_base::ui_locale::tr(key), None, cx)
                });
            }
            views::shell::install_globals(&state, user_input, cx);
            #[cfg(target_os = "macos")]
            mac_terminate::attach(&state, cx);
            #[cfg(target_os = "macos")]
            app_menu::install(state.clone(), cx);
            if mode.capabilities().mcp_agents {
                agent_api::init(state.read(cx).store.clone(), arguments.demo, cx);
                agents::install(state.clone(), cx);
                agent_direct::install(state.clone(), cx);
            }
            if arguments.demo {
                demo::start_session(&state, cx);
                let org = state.read(cx).orgs.active_org().cloned();
                tenant_profile::set_org(org, cx);
                tenant_profile::seed_demo(cx);
                active_appearance::reapply(cx);
                active_appearance::override_for_session(arguments.scheme, arguments.theme, cx);
            }
            if let Some(events) = events {
                events.forward(state.clone(), cx);
            }

            // The main window decides when to quit (see `main_window`): closing it into
            // the tray leaves the app running without windows.
            cx.set_quit_mode(QuitMode::Explicit);
            // The command line only applies to the first window, not to one reopened from the tray.
            let first_open = std::cell::Cell::new(Some((
                arguments.open_target,
                Startup {
                    switcher_query: arguments.switcher_query,
                    composer_text: arguments.composer_text,
                    reply_to_last: arguments.reply_to_last,
                    launched_by_autostart: arguments.autostart,
                },
            )));
            main_window::install(
                move |cx| {
                    let (open_target, startup) = first_open.take().unwrap_or_default();
                    let state = state.clone();
                    let store = state.read(cx).store.clone();
                    let options = main_window_options(&store, cx);
                    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                        cx.new(|cx| {
                            window_placement::track_main_window(store, window, cx);
                            AppShell::new(state, open_target, startup, window, cx)
                        })
                    });
                    match opened {
                        Ok((handle, _)) => Some(handle.into()),
                        Err(error) => {
                            log::error!("failed to open the main window: {error}");
                            None
                        }
                    }
                },
                cx,
            )
            .expect("failed to open window");
            cx.on_window_closed(|cx, closed| {
                if main_window::note_closed(closed, cx) {
                    cx.quit();
                }
            })
            .detach();
            #[cfg(target_os = "linux")]
            if !arguments.demo {
                linux_install::start(cx);
            }
            if !arguments.demo {
                linux_update::start(cx);
            }
            if !arguments.autostart {
                cx.activate(true);
            }
            cx.spawn(async move |cx| {
                loop {
                    app_base::native_dumps::heartbeat();
                    cx.background_executor().timer(HEARTBEAT_INTERVAL).await;
                }
            })
            .detach();
        });
    presence.on_exit(ENDPOINT_UNREGISTER_TIMEOUT);
    #[cfg(target_os = "linux")]
    if let Some(browser) = browser_on_exit {
        browser.stop();
    }
    #[cfg(windows)]
    updater::exit_now();
}

#[cfg(test)]
mod tests {
    use super::{
        ADMIT_ALL_FLAG, Arguments, CALL_FLAG, HANG_UP_FLAG, JOIN_FLAG, RemoteCommand, UNMUTE_FLAG,
        autostart, diagnostics, parse_arguments,
    };

    fn parse(input: &[&str]) -> Result<Arguments, String> {
        parse_arguments(input.iter().map(|argument| argument.to_string()))
    }

    #[test]
    fn the_account_is_read_with_a_space_or_an_equals_sign() {
        for input in [["--account", "work"].as_slice(), &["--account=work"]] {
            let arguments = parse(input).expect("parsed");
            assert_eq!(arguments.account.as_deref(), Some("work"), "{input:?}");
        }
        assert_eq!(
            parse(&["--account"]).expect("parsed").account.as_deref(),
            Some("")
        );
    }

    #[test]
    fn call_automation_is_a_flag_only_of_builds_made_for_it() {
        let parsed = parse(&[super::CALL_AUTOMATION_FLAG]);
        if super::CALL_AUTOMATION_BUILD {
            assert!(parsed.expect("parsed").call_automation);
        } else {
            assert!(parsed.is_err());
        }
    }

    #[test]
    fn unknown_arguments_are_rejected() {
        for (input, rejected) in [
            (["--acount", "work"].as_slice(), "--acount"),
            (&["--demo --account work"], "--demo --account work"),
            (&["--demo", "work"], "work"),
            (&["-d"], "-d"),
            (&["--account-work"], "--account-work"),
            (&["msteams:/l/chat/0/0"], "msteams:/l/chat/0/0"),
        ] {
            assert_eq!(
                parse(input).err(),
                Some(format!("unknown argument {rejected:?}")),
                "{input:?}"
            );
        }
    }

    #[test]
    fn every_flag_the_app_passes_itself_is_accepted() {
        let input = [
            "--demo",
            "--account",
            "work",
            "--read-only",
            "--switcher",
            "--query",
            "text",
            "--type",
            "text",
            "--reply-last",
            "--channels-tab",
            autostart::AUTOSTART_FLAG,
            diagnostics::DEBUG_LOG_FLAG,
            "--demo-sync",
            "2.5",
            JOIN_FLAG,
            "https://teams.microsoft.com/l/meetup-join/x",
            HANG_UP_FLAG,
            ADMIT_ALL_FLAG,
            UNMUTE_FLAG,
            CALL_FLAG,
            "echo",
            "--database",
            "/tmp/cache.db",
            "--endpoint",
            "http://127.0.0.1:9222",
            "--open",
            "1",
            app_base::orgs::OPEN_CONVERSATION_FLAG,
            "19:x@thread.v2",
            "--open-channel",
            "1",
            app_base::orgs::ORG_FLAG,
            "Contoso",
        ];
        let arguments = parse(&input).expect("parsed");
        assert!(arguments.demo && arguments.read_only && arguments.autostart);
        assert_eq!(arguments.org.as_deref(), Some("Contoso"));
        assert_eq!(arguments.remote_command, Some(RemoteCommand::EchoCall));
        assert!(parse(&[]).is_ok());
    }
}

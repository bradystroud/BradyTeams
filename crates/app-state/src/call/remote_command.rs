use std::sync::atomic::{AtomicBool, Ordering};

use calling::{CallCommand, DeviceChoice, MuteCommand, ShareKind};
use gpui_kit::*;
use serde_json::json;

use super::join::JoinMode;
use crate::app_state::AppState;

pub use app_base::start_flags::{ADMIT_ALL_FLAG, CALL_FLAG, HANG_UP_FLAG, JOIN_FLAG, UNMUTE_FLAG};
const JOIN_COMMAND: &str = "join ";
const HANG_UP_COMMAND: &str = "hang-up";
const ADMIT_ALL_COMMAND: &str = "admit-all";
const UNMUTE_COMMAND: &str = "unmute";
const MUTE_COMMAND: &str = "mute";
const CAMERA_ON_COMMAND: &str = "camera on";
const CAMERA_OFF_COMMAND: &str = "camera off";
const SHARE_SOURCES_COMMAND: &str = "share-sources";
const SHARE_COMMAND: &str = "share";
const STOP_SHARE_COMMAND: &str = "stop-share";
const STATS_COMMAND: &str = "stats ";
const INPUT_COMMAND: &str = "input ";
const ECHO_COMMAND: &str = "echo";
const HOLD_COMMAND: &str = "hold";
const RESUME_COMMAND: &str = "resume";
const ORG_COMMAND: &str = "org ";
const DEFAULT_DEVICE: &str = "default";

/// Start flag of the running instance that lets forwarded commands drive a call.
pub const CALL_AUTOMATION_FLAG: &str = "--call-automation";
/// Whether this build takes [`CALL_AUTOMATION_FLAG`]. Any program of the user can start the app
/// with a flag, and the build people use every day holds the microphone, camera and screen
/// permissions. So a release build has no such flag, unless it was built with the
/// `call-automation` feature for the call end-to-end scripts.
pub const CALL_AUTOMATION_BUILD: bool = cfg!(any(debug_assertions, feature = "call-automation"));

static CALL_AUTOMATION: AtomicBool = AtomicBool::new(false);

pub fn allow_call_automation() {
    CALL_AUTOMATION.store(CALL_AUTOMATION_BUILD, Ordering::Release);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCommand {
    Join(String),
    HangUp,
    AdmitAll,
    Unmute,
    Mute,
    Camera(bool),
    RefreshShareSources,
    ShareScreen,
    StopShare,
    Stats(String),
    Input(String),
    EchoCall,
    Hold(bool),
    /// `teams --org` while the account runs: open that org, as the account menu does.
    Org(String),
}

impl RemoteCommand {
    pub fn encode(&self) -> String {
        match self {
            RemoteCommand::Join(link) => format!("{JOIN_COMMAND}{link}"),
            RemoteCommand::HangUp => HANG_UP_COMMAND.to_owned(),
            RemoteCommand::AdmitAll => ADMIT_ALL_COMMAND.to_owned(),
            RemoteCommand::Unmute => UNMUTE_COMMAND.to_owned(),
            RemoteCommand::Mute => MUTE_COMMAND.to_owned(),
            RemoteCommand::Camera(true) => CAMERA_ON_COMMAND.to_owned(),
            RemoteCommand::Camera(false) => CAMERA_OFF_COMMAND.to_owned(),
            RemoteCommand::RefreshShareSources => SHARE_SOURCES_COMMAND.to_owned(),
            RemoteCommand::ShareScreen => SHARE_COMMAND.to_owned(),
            RemoteCommand::StopShare => STOP_SHARE_COMMAND.to_owned(),
            RemoteCommand::Stats(path) => format!("{STATS_COMMAND}{path}"),
            RemoteCommand::Input(name) => format!("{INPUT_COMMAND}{name}"),
            RemoteCommand::EchoCall => ECHO_COMMAND.to_owned(),
            RemoteCommand::Org(org) => format!("{ORG_COMMAND}{org}"),
            RemoteCommand::Hold(true) => HOLD_COMMAND.to_owned(),
            RemoteCommand::Hold(false) => RESUME_COMMAND.to_owned(),
        }
    }

    pub fn decode(text: &str) -> Option<RemoteCommand> {
        match text {
            HANG_UP_COMMAND => return Some(RemoteCommand::HangUp),
            ADMIT_ALL_COMMAND => return Some(RemoteCommand::AdmitAll),
            UNMUTE_COMMAND => return Some(RemoteCommand::Unmute),
            MUTE_COMMAND => return Some(RemoteCommand::Mute),
            CAMERA_ON_COMMAND => return Some(RemoteCommand::Camera(true)),
            CAMERA_OFF_COMMAND => return Some(RemoteCommand::Camera(false)),
            SHARE_SOURCES_COMMAND => return Some(RemoteCommand::RefreshShareSources),
            SHARE_COMMAND => return Some(RemoteCommand::ShareScreen),
            STOP_SHARE_COMMAND => return Some(RemoteCommand::StopShare),
            ECHO_COMMAND => return Some(RemoteCommand::EchoCall),
            HOLD_COMMAND => return Some(RemoteCommand::Hold(true)),
            RESUME_COMMAND => return Some(RemoteCommand::Hold(false)),
            _ => {}
        }
        if let Some(name) = text.strip_prefix(INPUT_COMMAND).map(str::trim) {
            return (!name.is_empty()).then(|| RemoteCommand::Input(name.to_owned()));
        }
        if let Some(org) = text.strip_prefix(ORG_COMMAND).map(str::trim) {
            return (!org.is_empty()).then(|| RemoteCommand::Org(org.to_owned()));
        }
        if let Some(path) = text.strip_prefix(STATS_COMMAND).map(str::trim) {
            return (!path.is_empty()).then(|| RemoteCommand::Stats(path.to_owned()));
        }
        let link = text.strip_prefix(JOIN_COMMAND)?.trim();
        (!link.is_empty()).then(|| RemoteCommand::Join(link.to_owned()))
    }

    /// Whether the command only opens the pre-join screen, opens an org or stops sending. The single-instance
    /// channel cannot tell who connected, so anything that sends the microphone, the camera or
    /// the screen, lets people in or writes a file needs `CALL_AUTOMATION_FLAG`.
    fn runs_without_automation(&self) -> bool {
        matches!(
            self,
            RemoteCommand::Join(_)
                | RemoteCommand::Org(_)
                | RemoteCommand::HangUp
                | RemoteCommand::Mute
                | RemoteCommand::Camera(false)
                | RemoteCommand::StopShare
        )
    }
}

impl AppState {
    /// Commands a second `teams` process forwards, used by the call end-to-end test.
    pub fn run_remote_command(&mut self, text: &str, cx: &mut Context<Self>) {
        let automation = CALL_AUTOMATION_BUILD && CALL_AUTOMATION.load(Ordering::Acquire);
        let command = RemoteCommand::decode(text)
            .filter(|command| automation || command.runs_without_automation());
        match command {
            Some(RemoteCommand::Join(link)) => {
                let mode = if automation {
                    JoinMode::Direct
                } else {
                    JoinMode::Prejoin
                };
                self.join_link(&link, mode, cx);
            }
            Some(RemoteCommand::Org(org)) => self.open_requested_org(&org, cx),
            Some(RemoteCommand::HangUp) => self.leave_call(cx),
            Some(RemoteCommand::AdmitAll) => self.admit_all_call_guests(cx),
            Some(RemoteCommand::Unmute) => {
                self.send_call_command(CallCommand::Mute(MuteCommand::Unmute))
            }
            Some(RemoteCommand::Mute) => {
                self.send_call_command(CallCommand::Mute(MuteCommand::Mute))
            }
            Some(RemoteCommand::Camera(on)) => self.send_call_command(CallCommand::SetCamera(on)),
            Some(RemoteCommand::RefreshShareSources) => {
                self.send_call_command(CallCommand::RefreshShareSources)
            }
            Some(RemoteCommand::ShareScreen) => self.share_first_screen(),
            Some(RemoteCommand::StopShare) => self.send_call_command(CallCommand::StopShare),
            Some(RemoteCommand::Input(name)) => self.switch_input_for_test(&name),
            Some(RemoteCommand::EchoCall) => self.start_test_call(cx),
            Some(RemoteCommand::Hold(hold)) => self.send_call_command(CallCommand::Hold(hold)),
            Some(RemoteCommand::Stats(path)) => {
                let _ = std::fs::write(path, self.call_stats().to_string());
            }
            None => {}
        }
    }

    fn share_first_screen(&self) {
        let screen = self.call.as_ref().and_then(|call| {
            call.model
                .share_sources
                .iter()
                .find(|source| source.kind == ShareKind::Screen)
                .cloned()
        });
        if let Some(screen) = screen {
            self.send_call_command(CallCommand::StartShare(screen));
        }
    }

    /// Switches the call's microphone without saving it as the user's choice.
    fn switch_input_for_test(&self, name: &str) {
        if name == DEFAULT_DEVICE {
            self.send_call_command(CallCommand::SelectInput(DeviceChoice::SystemDefault));
            return;
        }
        let wanted = name.to_lowercase();
        let device = self.call.as_ref().and_then(|call| {
            call.model
                .devices
                .inputs
                .iter()
                .find(|device| device.name.to_lowercase().contains(&wanted))
                .map(|device| device.key())
        });
        if let Some(key) = device {
            self.send_call_command(CallCommand::SelectInput(DeviceChoice::Device(key)));
        }
    }

    fn call_stats(&self) -> serde_json::Value {
        let Some(call) = self.call.as_ref() else {
            return json!({ "inCall": false });
        };
        let model = &call.model;
        let sample = model.last_sample.clone().unwrap_or_default();
        json!({
            "inCall": true,
            "state": format!("{:?}", model.state),
            "muted": model.muted,
            "input": format!("{:?}", model.input),
            "hold": format!("{:?}", model.hold),
            "cameraOn": model.camera_on,
            "localShare": model.local_share_source.as_ref().map(|source| source.label()),
            "screenSharer": model.screen_sharer,
            "shareSources": model.share_sources.len(),
            "tiles": model.tiles.len(),
            "audioInPackets": sample.audio_in_packets,
            "audioOutPackets": sample.audio_out_packets,
            "audioInLevel": sample.audio_in_level,
            "audioOutLevel": sample.audio_out_level,
            "videoInPackets": sample.video.inbound_packets,
            "videoInFramesDecoded": sample.video.inbound_frames_decoded,
            "videoInSize": [sample.video.inbound_width, sample.video.inbound_height],
            "videoFramesReceived": sample.video.frames_received,
            "videoFramesPublished": sample.video.frames_published,
            "videoOutPackets": sample.video.outbound_packets,
            "videoOutFramesEncoded": sample.video.outbound_frames_encoded,
            "videoOutSize": [sample.video.outbound_width, sample.video.outbound_height],
            "shareInPackets": sample.share_in_packets,
            "shareOutPackets": sample.share_out_packets,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::RemoteCommand;

    #[test]
    fn commands_survive_the_trip_through_the_pipe() {
        for command in [
            RemoteCommand::Join("https://teams.microsoft.com/l/meetup-join/x".to_owned()),
            RemoteCommand::HangUp,
            RemoteCommand::AdmitAll,
            RemoteCommand::Unmute,
            RemoteCommand::Mute,
            RemoteCommand::Camera(true),
            RemoteCommand::Camera(false),
            RemoteCommand::RefreshShareSources,
            RemoteCommand::ShareScreen,
            RemoteCommand::StopShare,
            RemoteCommand::Stats("C:\\temp\\stats.json".to_owned()),
            RemoteCommand::Input("cable output".to_owned()),
            RemoteCommand::EchoCall,
            RemoteCommand::Hold(true),
            RemoteCommand::Hold(false),
            RemoteCommand::Org("Contoso Ltd".to_owned()),
        ] {
            assert_eq!(RemoteCommand::decode(&command.encode()), Some(command));
        }
        assert_eq!(RemoteCommand::decode("join  "), None);
        assert_eq!(RemoteCommand::decode("org  "), None);
        assert_eq!(RemoteCommand::decode("reboot"), None);
    }

    #[test]
    fn only_commands_that_stop_sending_run_without_automation() {
        for command in [
            RemoteCommand::Join("https://teams.microsoft.com/l/meetup-join/x".to_owned()),
            RemoteCommand::HangUp,
            RemoteCommand::Mute,
            RemoteCommand::Camera(false),
            RemoteCommand::StopShare,
            RemoteCommand::Org("Contoso".to_owned()),
        ] {
            assert!(command.runs_without_automation(), "{command:?}");
        }
        for command in [
            RemoteCommand::AdmitAll,
            RemoteCommand::Unmute,
            RemoteCommand::Camera(true),
            RemoteCommand::RefreshShareSources,
            RemoteCommand::ShareScreen,
            RemoteCommand::Stats("/tmp/stats.json".to_owned()),
            RemoteCommand::Input("cable output".to_owned()),
            RemoteCommand::EchoCall,
            RemoteCommand::Hold(true),
            RemoteCommand::Hold(false),
        ] {
            assert!(!command.runs_without_automation(), "{command:?}");
        }
    }
}

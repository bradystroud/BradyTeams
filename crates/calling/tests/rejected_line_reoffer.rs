//! A 1:1 peer re-offers a line we rejected: Teams sends it on port 0 with no `a=mid` and no
//! transport attributes. The offer that turns the screen share on must still apply.
//! WebRTC accepts the missing mid on a rejected line, but not a rejected line on port 9.
use calling::devices::shared_factory;
use calling::sdp::{from_teams_offer, parse};
use calling::video_layout::add_one_to_one_lines;
use libwebrtc::audio_source::native::NativeAudioSource;
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::prelude::*;
use libwebrtc::rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit};
use libwebrtc::session_description::SdpType;

fn description(text: &str, kind: SdpType) -> SessionDescription {
    SessionDescription::parse(text, kind).unwrap()
}

fn add_receive_video(peer: &PeerConnection) -> RtpTransceiver {
    peer.add_transceiver_for_media(
        MediaType::Video,
        RtpTransceiverInit {
            direction: RtpTransceiverDirection::SendRecv,
            stream_ids: Vec::new(),
            send_encodings: Vec::new(),
        },
    )
    .unwrap()
}

/// Rewrites a browser section the way Teams sends a line it rejected: no mid, no transport.
fn as_teams_rejected(sdp: &str, rejected_index: usize) -> String {
    let mut out = String::new();
    let mut index = None::<usize>;
    for line in sdp.split("\r\n").filter(|line| !line.is_empty()) {
        if line.starts_with("m=") {
            index = Some(index.map_or(0, |index| index + 1));
        }
        if index == Some(rejected_index)
            && [
                "a=mid:",
                "a=fingerprint:",
                "a=ice-ufrag:",
                "a=ice-pwd:",
                "a=setup:",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        {
            continue;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out
}

/// Builds a connected-in-SDP 1:1 pair where we rejected a fourth video line the peer added,
/// and returns our peer and the peer's next offer, which also turns the share on.
async fn share_reoffer_after_a_rejected_line() -> (PeerConnection, String, usize) {
    let factory = shared_factory();
    let ours = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let theirs = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let source = NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100);
    let track = factory.create_audio_track("microphone", source);
    ours.add_transceiver(
        MediaStreamTrack::Audio(track),
        RtpTransceiverInit {
            direction: RtpTransceiverDirection::SendRecv,
            stream_ids: vec!["microphone".into()],
            send_encodings: Vec::new(),
        },
    )
    .unwrap();
    add_one_to_one_lines(&ours, &factory).unwrap();

    let offer = ours.create_offer(OfferOptions::default()).await.unwrap();
    ours.set_local_description(offer.clone()).await.unwrap();
    theirs.set_remote_description(offer).await.unwrap();
    let answer = theirs
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    theirs.set_local_description(answer.clone()).await.unwrap();
    ours.set_remote_description(answer).await.unwrap();

    // The peer adds a video line, and we reject it.
    add_receive_video(&theirs);
    let offer = theirs.create_offer(OfferOptions::default()).await.unwrap();
    theirs.set_local_description(offer.clone()).await.unwrap();
    ours.set_remote_description(offer).await.unwrap();
    let answer = ours.create_answer(AnswerOptions::default()).await.unwrap();
    ours.set_local_description(answer.clone()).await.unwrap();
    theirs.set_remote_description(answer).await.unwrap();
    let extra = ours.transceivers().into_iter().last().unwrap();
    extra.stop().unwrap();
    let offer = ours.create_offer(OfferOptions::default()).await.unwrap();
    ours.set_local_description(offer.clone()).await.unwrap();
    theirs.set_remote_description(offer).await.unwrap();
    let answer = theirs
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    theirs.set_local_description(answer.clone()).await.unwrap();
    ours.set_remote_description(answer).await.unwrap();

    // The peer starts to share on the share line (index 2) and offers again.
    theirs.transceivers()[2]
        .set_direction(RtpTransceiverDirection::SendOnly)
        .unwrap();
    let reoffer = theirs.create_offer(OfferOptions::default()).await.unwrap();
    let rejected_index = parse(&reoffer.to_string())
        .unwrap()
        .media
        .iter()
        .position(|line| line.port == "0")
        .expect("the re-offer keeps the rejected line");
    let teams = as_teams_rejected(&reoffer.to_string(), rejected_index);
    (ours, teams, rejected_index)
}

#[tokio::test]
async fn a_share_offer_applies_after_a_line_was_rejected() {
    let (ours, teams, rejected_index) = share_reoffer_after_a_rejected_line().await;
    let remote = from_teams_offer(&teams).unwrap();
    let browser = parse(&remote.browser_sdp).unwrap();
    assert_eq!(browser.media[rejected_index].port, "0");
    ours.set_remote_description(description(&remote.browser_sdp, SdpType::Offer))
        .await
        .unwrap();
}

use super::attestation::{parse_accepted_digests, VerifiedEnclave};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudSealError {
    Outdated,

    SealFailed,

    KeyLostAfterSend,

    OutdatedAfterSend,

    ResponseBroken,

    SealRefused,

    PlaintextRefused,
}

impl CloudSealError {
    pub const ALL: [Self; 7] = [
        Self::Outdated,
        Self::SealFailed,
        Self::KeyLostAfterSend,
        Self::OutdatedAfterSend,
        Self::ResponseBroken,
        Self::SealRefused,
        Self::PlaintextRefused,
    ];

    pub fn notice_id(self) -> &'static str {
        match self {
            Self::Outdated => "seal_outdated",
            Self::SealFailed => "seal_failed",
            Self::KeyLostAfterSend => "seal_key_lost",
            Self::OutdatedAfterSend => "seal_outdated_after_send",
            Self::ResponseBroken => "seal_response_broken",
            Self::SealRefused => "seal_refused",
            Self::PlaintextRefused => "plaintext_refused",
        }
    }

    pub fn is_worth_retrying(self) -> bool {
        matches!(self, Self::KeyLostAfterSend)
    }
}

pub const UPDATE_REQUIRED_MESSAGE: &str = "アプリの更新が必要です";

impl std::fmt::Display for CloudSealError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {

            Self::Outdated => UPDATE_REQUIRED_MESSAGE,
            Self::SealFailed => "音声を保護できなかったため、送信を中止しました",
            Self::KeyLostAfterSend => {
                "サーバーに送り直せませんでした。もう一度お試しください（音声は保護して送りました）"
            }
            Self::OutdatedAfterSend => UPDATE_REQUIRED_MESSAGE,
            Self::ResponseBroken => {
                "保護された応答を受け取れませんでした。時間をおいて試してください（音声は保護して送りました）"
            }
            Self::SealRefused => {
                "サーバーが、保護された送信として受け付けませんでした。時間をおいて試してください（音声は保護して送りました）"
            }
            Self::PlaintextRefused => "サーバーが、保護されていない送信を受け付けませんでした",
        };
        write!(f, "{}", message)
    }
}

impl std::error::Error for CloudSealError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadPolicy {
    pub accepted_image_digests: Vec<String>,
}

impl UploadPolicy {
    pub fn from_settings(accepted_digests_raw: Option<&str>) -> Self {
        Self {
            accepted_image_digests: parse_accepted_digests(
                accepted_digests_raw.unwrap_or_default(),
            ),
        }
    }

    pub fn from_build() -> Self {
        Self::from_settings(option_env!("ANONEN_ACCEPTED_IMAGE_DIGESTS"))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PlaintextPermit(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoKeyReason {
    UnknownImage,

    NoAttestation,

    Other,
}

#[derive(Debug, Clone)]
pub enum UploadRoute {
    Sealed(VerifiedEnclave),

    Plaintext(PlaintextPermit),
}

#[derive(Debug, Default)]
pub struct RecordingSealState {
    sealed_once: bool,
    stale_retried: bool,

    plaintext_refused: bool,
}

impl RecordingSealState {
    pub fn sealed_once(&self) -> bool {
        self.sealed_once
    }
}

pub fn decide_upload(
    state: &mut RecordingSealState,
    enclave: Option<VerifiedEnclave>,
    reason: NoKeyReason,
) -> Result<UploadRoute, CloudSealError> {
    let Some(enclave) = enclave else {
        let sent_anything = state.sealed_once || state.plaintext_refused;
        return match reason {
            NoKeyReason::UnknownImage if sent_anything => Err(CloudSealError::OutdatedAfterSend),
            NoKeyReason::UnknownImage => Err(CloudSealError::Outdated),
            _ if state.plaintext_refused => Err(CloudSealError::PlaintextRefused),
            NoKeyReason::Other if state.sealed_once => Err(CloudSealError::KeyLostAfterSend),
            NoKeyReason::NoAttestation | NoKeyReason::Other => {
                Ok(UploadRoute::Plaintext(PlaintextPermit(())))
            }
        };
    };
    state.sealed_once = true;
    Ok(UploadRoute::Sealed(enclave))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealErrorAction {
    RefetchKeyAndRetry,

    Stop(CloudSealError),

    StopWithGatewayError,

    NotSealing,
}

pub fn on_gateway_error(
    state: &mut RecordingSealState,
    http_status: u16,
    code: &str,
) -> SealErrorAction {
    if http_status == 409 && code == "stale_enclave_key" && state.sealed_once {
        if state.stale_retried {
            return SealErrorAction::StopWithGatewayError;
        }
        state.stale_retried = true;
        return SealErrorAction::RefetchKeyAndRetry;
    }

    if code == "seal_failed" {
        return SealErrorAction::Stop(CloudSealError::SealFailed);
    }
    if matches!(
        code,
        "sealed_response_missing" | "sealed_response_unreadable"
    ) {
        return SealErrorAction::Stop(CloudSealError::ResponseBroken);
    }
    if http_status == 400 && code == "sealed_required" {
        if state.sealed_once {
            return SealErrorAction::Stop(CloudSealError::SealRefused);
        }
        if state.plaintext_refused {
            return SealErrorAction::Stop(CloudSealError::PlaintextRefused);
        }
        state.plaintext_refused = true;
        return SealErrorAction::RefetchKeyAndRetry;
    }
    SealErrorAction::NotSealing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_build_carries_the_committed_accepted_list() {
        let committed: Vec<String> = include_str!("../../accepted-digests.txt")
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(str::to_ascii_lowercase)
            .collect();
        let baked = option_env!("ANONEN_ACCEPTED_IMAGE_DIGESTS")
            .map(parse_accepted_digests)
            .unwrap_or_default();
        assert_eq!(baked, committed);
        assert_eq!(UploadPolicy::from_build().accepted_image_digests, committed);
    }

    #[test]
    fn a_missing_list_accepts_nothing() {
        assert!(
            UploadPolicy::from_settings(None)
                .accepted_image_digests
                .is_empty(),
            "empty accepts nothing, not everything"
        );
    }

    fn enclave() -> VerifiedEnclave {
        VerifiedEnclave {
            public_key: vec![7; 32],
            key_id_hex: "00".repeat(32),
            image_digest: format!("sha256:{}", "ab".repeat(32)),
            expires_at_seconds: 0,
        }
    }

    fn sealed_once() -> RecordingSealState {
        let mut state = RecordingSealState::default();
        decide_upload(&mut state, Some(enclave()), NoKeyReason::Other).unwrap();
        state
    }

    fn plaintext_refused() -> RecordingSealState {
        let mut state = RecordingSealState::default();
        assert!(matches!(
            decide_upload(&mut state, None, NoKeyReason::Other),
            Ok(UploadRoute::Plaintext(_))
        ));
        assert_eq!(
            on_gateway_error(&mut state, 400, "sealed_required"),
            SealErrorAction::RefetchKeyAndRetry
        );
        state
    }

    #[test]
    fn a_verified_key_is_always_used() {
        let mut state = RecordingSealState::default();
        match decide_upload(&mut state, Some(enclave()), NoKeyReason::Other) {
            Ok(UploadRoute::Sealed(e)) => assert_eq!(e.key_id_hex, "00".repeat(32)),
            other => panic!("a key must never be ignored: {other:?}"),
        }
        assert!(state.sealed_once());
    }

    #[test]
    fn a_gateway_without_attestation_gets_the_audio_over_https_without_the_seal() {
        let mut state = RecordingSealState::default();
        match decide_upload(&mut state, None, NoKeyReason::Other) {
            Ok(UploadRoute::Plaintext(_permit)) => {}
            other => panic!("no key must fall back to an unsealed send: {other:?}"),
        }
        assert!(!state.sealed_once());
    }

    #[test]
    fn a_genuine_enclave_with_an_image_we_do_not_accept_still_refuses_before_sending() {
        let mut state = RecordingSealState::default();
        assert_eq!(
            decide_upload(&mut state, None, NoKeyReason::UnknownImage).unwrap_err(),
            CloudSealError::Outdated
        );
        assert!(!state.sealed_once());
    }

    #[test]
    fn a_gateway_that_says_it_has_no_attestation_gets_the_audio_without_the_seal() {
        let mut state = RecordingSealState::default();
        assert!(matches!(
            decide_upload(&mut state, None, NoKeyReason::NoAttestation),
            Ok(UploadRoute::Plaintext(_))
        ));
    }

    #[test]
    fn after_sealing_once_there_is_no_unsealed_send() {
        let mut state = sealed_once();
        assert_eq!(
            decide_upload(&mut state, None, NoKeyReason::Other).unwrap_err(),
            CloudSealError::KeyLostAfterSend
        );
    }

    #[test]
    fn the_switch_to_a_plain_server_does_not_lose_the_first_recording() {
        let mut state = sealed_once();
        assert_eq!(
            on_gateway_error(&mut state, 409, "stale_enclave_key"),
            SealErrorAction::RefetchKeyAndRetry
        );
        assert!(matches!(
            decide_upload(&mut state, None, NoKeyReason::NoAttestation),
            Ok(UploadRoute::Plaintext(_))
        ));

        assert_eq!(
            on_gateway_error(&mut state, 400, "sealed_required"),
            SealErrorAction::Stop(CloudSealError::SealRefused)
        );
    }

    #[test]
    fn after_sealing_once_an_unknown_image_is_reported_without_saying_nothing_was_sent() {
        let mut state = sealed_once();
        let error = decide_upload(&mut state, None, NoKeyReason::UnknownImage).unwrap_err();
        assert_eq!(error, CloudSealError::OutdatedAfterSend);
        assert!(!error.to_string().contains("送っていません"));
        assert!(!error.to_string().contains("もう一度お試しください"));
        assert!(error.to_string().contains("更新"));
    }

    #[test]
    fn an_unsealed_upload_told_to_seal_refetches_the_key_once_and_retries_sealed() {
        let mut state = plaintext_refused();
        match decide_upload(&mut state, Some(enclave()), NoKeyReason::Other) {
            Ok(UploadRoute::Sealed(_)) => {}
            other => panic!("the retry must be sealed: {other:?}"),
        }
        assert!(state.sealed_once());

        assert_eq!(
            on_gateway_error(&mut state, 400, "sealed_required"),
            SealErrorAction::Stop(CloudSealError::SealRefused)
        );
    }

    #[test]
    fn an_unsealed_upload_told_to_seal_is_not_sent_unsealed_a_second_time() {
        for reason in [NoKeyReason::Other, NoKeyReason::NoAttestation] {
            let mut state = plaintext_refused();
            assert_eq!(
                decide_upload(&mut state, None, reason).unwrap_err(),
                CloudSealError::PlaintextRefused,
                "{reason:?}"
            );
        }
        assert!(!CloudSealError::PlaintextRefused
            .to_string()
            .contains("保護して送りました"));
        assert!(!CloudSealError::PlaintextRefused
            .to_string()
            .contains("送っていません"));

        let mut state = plaintext_refused();
        assert_eq!(
            decide_upload(&mut state, None, NoKeyReason::UnknownImage).unwrap_err(),
            CloudSealError::OutdatedAfterSend
        );
    }

    #[test]
    fn sealed_required_earns_only_one_refetch() {
        let mut state = plaintext_refused();
        assert_eq!(
            on_gateway_error(&mut state, 400, "sealed_required"),
            SealErrorAction::Stop(CloudSealError::PlaintextRefused)
        );
    }

    #[test]
    fn no_error_that_can_follow_a_send_says_nothing_was_sent() {
        for reason in [
            NoKeyReason::Other,
            NoKeyReason::UnknownImage,
            NoKeyReason::NoAttestation,
        ] {
            for mut state in [sealed_once(), plaintext_refused()] {
                let Err(error) = decide_upload(&mut state, None, reason) else {
                    continue;
                };
                assert!(
                    !error.to_string().contains("送っていません"),
                    "after a send: {error}"
                );
            }
        }
        for error in [
            CloudSealError::KeyLostAfterSend,
            CloudSealError::ResponseBroken,
            CloudSealError::SealRefused,
        ] {
            assert!(!error.to_string().contains("送っていません"), "{error}");

            assert!(
                error.to_string().contains("（音声は保護して送りました）"),
                "{error}"
            );
        }

        assert_eq!(
            CloudSealError::OutdatedAfterSend.to_string(),
            UPDATE_REQUIRED_MESSAGE
        );
    }

    #[test]
    fn no_message_states_what_this_side_cannot_know() {
        for error in CloudSealError::ALL {
            let text = error.to_string();
            for claim in [
                "開かれていません",
                "入れ替わり",
                "切り替わりました",
                "使えます",
                "保護されていませんでした",
            ] {
                assert!(!text.contains(claim), "{error:?} says {claim:?}: {text}");
            }
        }
    }

    #[test]
    fn a_failure_to_seal_does_not_claim_a_reply_was_unprotected() {
        let text = CloudSealError::SealFailed.to_string();
        assert!(!text.contains("応答"), "{text}");
        assert!(text.contains("送信を中止"), "{text}");
    }

    #[test]
    fn stale_key_after_sealing_retries_exactly_once_then_stops_without_downgrade() {
        let mut state = sealed_once();
        assert_eq!(
            on_gateway_error(&mut state, 409, "stale_enclave_key"),
            SealErrorAction::RefetchKeyAndRetry
        );
        assert_eq!(
            on_gateway_error(&mut state, 409, "stale_enclave_key"),
            SealErrorAction::StopWithGatewayError
        );

        assert_eq!(
            decide_upload(&mut state, None, NoKeyReason::Other).unwrap_err(),
            CloudSealError::KeyLostAfterSend
        );
    }

    #[test]
    fn stale_key_without_having_sealed_is_not_a_sealing_matter() {
        let mut state = RecordingSealState::default();
        assert_eq!(
            on_gateway_error(&mut state, 409, "stale_enclave_key"),
            SealErrorAction::NotSealing
        );
    }

    #[test]
    fn a_broken_seal_stops_the_recording() {
        for code in ["sealed_response_missing", "sealed_response_unreadable"] {
            let mut state = RecordingSealState::default();
            assert_eq!(
                on_gateway_error(&mut state, 200, code),
                SealErrorAction::Stop(CloudSealError::ResponseBroken),
                "{code}"
            );
        }
        let mut state = RecordingSealState::default();
        assert_eq!(
            on_gateway_error(&mut state, 0, "seal_failed"),
            SealErrorAction::Stop(CloudSealError::SealFailed)
        );
    }

    #[test]
    fn being_told_to_seal_after_sealing_is_not_blamed_on_the_app() {
        let mut state = sealed_once();
        assert_eq!(
            on_gateway_error(&mut state, 400, "sealed_required"),
            SealErrorAction::Stop(CloudSealError::SealRefused)
        );
        assert!(!CloudSealError::SealRefused.to_string().contains("更新"));
    }

    #[test]
    fn everything_else_is_left_to_the_generic_rules() {
        for (status, code) in [
            (401, "unauthorized"),
            (429, "cap_exceeded"),
            (502, "upstream_error"),
            (503, "server_busy"),
            (408, ""),
            (0, "client_misconfigured"),
            (400, "unknown_model"),
        ] {
            let mut state = RecordingSealState::default();
            assert_eq!(
                on_gateway_error(&mut state, status, code),
                SealErrorAction::NotSealing,
                "{status} {code}"
            );

            assert!(!state.plaintext_refused, "{status} {code}");
        }
    }

    #[test]
    fn the_messages_match_the_android_client_word_for_word() {
        let expected = [
            (CloudSealError::Outdated, "アプリの更新が必要です"),
            (
                CloudSealError::SealFailed,
                "音声を保護できなかったため、送信を中止しました",
            ),
            (
                CloudSealError::KeyLostAfterSend,
                "サーバーに送り直せませんでした。もう一度お試しください（音声は保護して送りました）",
            ),
            (CloudSealError::OutdatedAfterSend, "アプリの更新が必要です"),
            (
                CloudSealError::ResponseBroken,
                "保護された応答を受け取れませんでした。時間をおいて試してください（音声は保護して送りました）",
            ),
            (
                CloudSealError::SealRefused,
                "サーバーが、保護された送信として受け付けませんでした。時間をおいて試してください（音声は保護して送りました）",
            ),
            (
                CloudSealError::PlaintextRefused,
                "サーバーが、保護されていない送信を受け付けませんでした",
            ),
        ];
        assert_eq!(expected.len(), CloudSealError::ALL.len());
        for (error, text) in expected {
            assert_eq!(error.to_string(), text, "{error:?}");
        }
    }

    #[test]
    fn the_window_shows_the_same_sentence_in_japanese() {
        let translations: serde_json::Value = serde_json::from_str(include_str!(
            "../../../src/i18n/locales/ja/translation.json"
        ))
        .expect("ja/translation.json is valid JSON");
        let english: serde_json::Value = serde_json::from_str(include_str!(
            "../../../src/i18n/locales/en/translation.json"
        ))
        .expect("en/translation.json is valid JSON");
        for error in CloudSealError::ALL {
            let id = error.notice_id();
            assert_eq!(
                translations["errors"]["notice"][id].as_str(),
                Some(error.to_string().as_str()),
                "errors.notice.{id} in ja"
            );
            assert!(
                english["errors"]["notice"][id]
                    .as_str()
                    .is_some_and(|text| !text.is_empty()),
                "errors.notice.{id} is missing in en"
            );
        }
    }
}

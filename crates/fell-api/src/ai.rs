//! Shared AI feature and harness metadata.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum AiFeature {
    Summary,
    Ask,
    Triage,
    PlainEnglishSearch,
    DraftAssist,
}

impl AiFeature {
    pub const ALL: [Self; 5] = [
        Self::Summary,
        Self::Ask,
        Self::Triage,
        Self::PlainEnglishSearch,
        Self::DraftAssist,
    ];

    /// Stable key used for per-feature policy.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Ask => "ask",
            Self::Triage => "triage",
            Self::PlainEnglishSearch => "plain_english_search",
            Self::DraftAssist => "draft_assist",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Locality {
    /// The user declares that this harness runs a local model.
    Local,
    #[default]
    Remote,
}

/// The grammar used for preset and custom harness IDs in `agents.toml`.
pub fn valid_harness_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

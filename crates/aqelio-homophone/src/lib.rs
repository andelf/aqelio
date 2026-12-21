//! Rust implementation skeleton for sherpa-onnx style homophone replacement.

pub mod compiled;
pub mod lexicon;
pub mod official_examples;
pub mod phrase_matcher;
pub mod pronunciation;
pub mod replacer;

pub use compiled::{CompiledFormatError, CompiledReplacer};
pub use lexicon::{Lexicon, LexiconEntry};
pub use official_examples::{
    official_non_streaming_sense_voice_hr_config, official_test_hr_assets,
    official_test_hr_expected_text, OfficialFixturePaths, OfficialSenseVoiceHrConfig,
};
pub use phrase_matcher::match_phrases;
pub use pronunciation::pronounce_phrase;
pub use replacer::{
    build_rules_from_terms, replace_text, replace_text_from_files, ReplaceRuleSet, ReplacerConfig,
};

/// Pinyin lexicon embedded in the binary (~66k entries, 1.4 MB).
pub fn embedded_lexicon() -> Lexicon {
    Lexicon::parse(include_str!("../assets/lexicon.txt"))
}

/// Curated misrecognition rules shipped with the crate.
pub fn embedded_common_rules() -> ReplaceRuleSet {
    ReplaceRuleSet::parse(include_str!("../assets/common-mistakes.rules.txt"))
}

pub mod dictation;

//! Vocabulary and punctuation processing shared by both dictation paths.

use aqelio_core::config::{Settings, Term};
use aqelio_core::postprocess::apply_dictation_transforms;

use crate::{embedded_common_rules, Lexicon, ReplaceRuleSet};

pub fn build_rules(lexicon: &Lexicon, terms: &[Term]) -> ReplaceRuleSet {
    let mut pairs: Vec<(String, String)> = embedded_common_rules()
        .iter()
        .map(|(p, w)| (p.to_string(), w.to_string()))
        .collect();
    // extra rules from terms: pronunciation(replacement) → word, and
    // pronunciation(word) → word (normalizes any same-sound spelling)
    for t in terms {
        for source in std::iter::once(&t.word).chain(t.replacements.iter()) {
            if source.is_empty() {
                continue;
            }
            let pron = crate::pronounce_phrase(lexicon, source);
            if !pron.is_empty() && pron != **source && pron != t.word {
                pairs.push((pron, t.word.clone()));
            }
        }
    }
    let refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(p, w)| (p.as_str(), w.as_str()))
        .collect();
    ReplaceRuleSet::from_pairs(&refs)
}

pub fn postprocess(
    lexicon: &Lexicon,
    rules: &ReplaceRuleSet,
    settings: &Settings,
    text: &str,
) -> String {
    let mut out = text.trim().to_string();
    // 1. literal replacement of known misrecognitions
    for t in &settings.vocab.terms {
        for r in &t.replacements {
            if !r.is_empty() && r != &t.word && out.contains(r.as_str()) {
                out = out.replace(r.as_str(), &t.word);
            }
        }
    }
    // 2. pinyin homophone rules (Chinese readings)
    out = crate::replace_text(lexicon, rules, &Default::default(), &out);
    apply_dictation_transforms(&out, settings.postprocess.dictation_options())
}

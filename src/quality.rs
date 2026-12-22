//! Deterministic requirement-quality checks for agent-readable specifications.
//!
//! Agents read requirement bodies as specifications, so vague wording produces
//! confident wrong implementations. These heuristics flag language agents can
//! misread (REQ-LINT-003) and requirements with no checkable completion
//! condition (REQ-LINT-004). No LLM calls: the same text always gets the same
//! findings and score.
//!
//! Linked requirements: REQ-LINT-003, REQ-LINT-004

use std::collections::BTreeMap;

/// Sentences longer than this many words are flagged.
pub const MAX_SENTENCE_WORDS: usize = 30;
/// Runs of at least this many consecutive nouns are flagged as noun clusters.
pub const NOUN_CLUSTER_LEN: usize = 4;

/// Result of assessing one requirement body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityReport {
    /// 0-100; 100 means no findings.
    pub score: u8,
    /// Whether the body has a binding must/shall statement.
    pub has_binding: bool,
    /// Weak or unmeasurable terms and how often each occurs.
    pub weak_terms: BTreeMap<String, usize>,
    /// Whether a checkable completion condition was found.
    pub has_acceptance: bool,
    /// Number of sentences over `MAX_SENTENCE_WORDS` words.
    pub long_sentences: usize,
    /// Noun clusters found (each as the phrase itself).
    pub noun_clusters: Vec<String>,
}

impl QualityReport {
    /// Prose findings (REQ-LINT-003), excluding acceptance, which is reported
    /// separately (REQ-LINT-004).
    pub fn prose_findings(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.has_binding {
            out.push("no must/shall statement".to_string());
        }
        if !self.weak_terms.is_empty() {
            let terms: Vec<String> = self
                .weak_terms
                .iter()
                .map(|(t, n)| {
                    if *n > 1 {
                        format!("'{}' x{}", t, n)
                    } else {
                        format!("'{}'", t)
                    }
                })
                .collect();
            out.push(format!("weak terms {}", terms.join(", ")));
        }
        if self.long_sentences > 0 {
            out.push(format!(
                "{} sentence{} over {} words",
                self.long_sentences,
                if self.long_sentences == 1 { "" } else { "s" },
                MAX_SENTENCE_WORDS
            ));
        }
        if !self.noun_clusters.is_empty() {
            let shown: Vec<String> = self
                .noun_clusters
                .iter()
                .take(3)
                .map(|c| format!("'{}'", c))
                .collect();
            out.push(format!("noun clusters {}", shown.join(", ")));
        }
        out
    }
}

const WEAK_WORDS: &[&str] = &[
    "should",
    "may",
    "might",
    "could",
    "fast",
    "quick",
    "quickly",
    "easy",
    "easily",
    "simple",
    "simply",
    "user-friendly",
    "intuitive",
    "robust",
    "flexible",
    "seamless",
    "seamlessly",
    "adequate",
    "sufficient",
    "reasonable",
    "appropriate",
    "appropriately",
    "efficient",
    "efficiently",
    "various",
    "etc",
];

const WEAK_PHRASES: &[&str] = &[
    "as appropriate",
    "as needed",
    "if possible",
    "where possible",
    "and/or",
    "as soon as possible",
];

const OBSERVABLE_VERBS: &[&str] = &[
    "return", "returns", "output", "outputs", "print", "prints", "report", "reports", "exit",
    "exits", "fail", "fails", "reject", "rejects", "error", "errors", "emit", "emits", "write",
    "writes", "create", "creates", "produce", "produces", "show", "shows", "list", "lists", "warn",
    "warns", "display", "displays", "record", "records", "contain", "contains", "include",
    "includes", "flag", "flags",
];

/// Function words and common requirement verbs; any of these breaks a noun run.
const NON_NOUNS: &[&str] = &[
    "never",
    "always",
    "plus",
    "like",
    "unlike",
    "instead",
    "already",
    "still",
    "even",
    "ever",
    "often",
    "again",
    "once",
    "too",
    "enough",
    "rather",
    "quite",
    "yet",
    "upfront",
    "since",
    "beyond",
    "avoid",
    "avoids",
    "ensure",
    "ensures",
    "prevent",
    "prevents",
    "verify",
    "verifies",
    "resolve",
    "resolves",
    "edit",
    "edits",
    "fetch",
    "fetches",
    "install",
    "installs",
    "remain",
    "remains",
    "extend",
    "extends",
    "perform",
    "performs",
    "inspect",
    "inspects",
    "hold",
    "holds",
    "exist",
    "exists",
    "a",
    "an",
    "the",
    "this",
    "that",
    "these",
    "those",
    "of",
    "in",
    "on",
    "at",
    "to",
    "for",
    "from",
    "by",
    "with",
    "without",
    "into",
    "onto",
    "over",
    "under",
    "and",
    "or",
    "but",
    "nor",
    "not",
    "no",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "being",
    "has",
    "have",
    "had",
    "do",
    "does",
    "did",
    "will",
    "would",
    "can",
    "could",
    "should",
    "may",
    "might",
    "must",
    "shall",
    "it",
    "its",
    "they",
    "them",
    "their",
    "there",
    "here",
    "which",
    "who",
    "whom",
    "whose",
    "what",
    "when",
    "where",
    "why",
    "how",
    "as",
    "if",
    "then",
    "than",
    "so",
    "such",
    "each",
    "every",
    "any",
    "all",
    "some",
    "both",
    "either",
    "neither",
    "per",
    "via",
    "vs",
    "also",
    "only",
    "just",
    "very",
    "more",
    "most",
    "less",
    "least",
    "other",
    "another",
    "same",
    "own",
    "up",
    "out",
    "about",
    "across",
    "after",
    "before",
    "between",
    "during",
    "through",
    "until",
    "while",
    "against",
    "among",
    "within",
    "upon",
    "i",
    "we",
    "you",
    "he",
    "she",
    "our",
    "your",
    "my",
    "his",
    "her",
    "me",
    "us",
    "one",
    "two",
    "three",
    "add",
    "adds",
    "create",
    "creates",
    "support",
    "supports",
    "use",
    "uses",
    "run",
    "runs",
    "return",
    "returns",
    "show",
    "shows",
    "list",
    "lists",
    "check",
    "checks",
    "get",
    "gets",
    "set",
    "sets",
    "read",
    "reads",
    "write",
    "writes",
    "make",
    "makes",
    "need",
    "needs",
    "provide",
    "provides",
    "allow",
    "allows",
    "require",
    "requires",
    "include",
    "includes",
    "contain",
    "contains",
    "generate",
    "generates",
    "produce",
    "produces",
    "report",
    "reports",
    "detect",
    "detects",
    "record",
    "records",
    "store",
    "stores",
    "update",
    "updates",
    "remove",
    "removes",
    "find",
    "finds",
    "keep",
    "keeps",
    "load",
    "loads",
    "save",
    "saves",
    "parse",
    "parses",
    "print",
    "prints",
    "emit",
    "emits",
    "fail",
    "fails",
    "pass",
    "passes",
    "accept",
    "accepts",
    "reject",
    "rejects",
    "mark",
    "marks",
    "flag",
    "flags",
    "apply",
    "applies",
    "warn",
    "warns",
    "build",
    "builds",
    "track",
    "tracks",
    "link",
    "links",
    "map",
    "maps",
    "call",
    "calls",
    "send",
    "sends",
    "open",
    "opens",
    "skip",
    "skips",
    "trigger",
    "triggers",
    "handle",
    "handles",
    "enable",
    "enables",
    "let",
    "lets",
    "become",
    "becomes",
    "stay",
    "stays",
    "help",
    "helps",
    "exit",
    "exits",
    "show",
    "appear",
    "appears",
    "match",
    "matches",
    "count",
    "counts",
    "compare",
    "compares",
];

/// Assess a requirement body. `structured_acceptance` is true when the node
/// carries given/when/then acceptance tests outside its body.
pub fn assess(body: &str, structured_acceptance: bool) -> QualityReport {
    let text = strip_code_and_urls(body);
    let sentences = split_sentences(&text);
    let lower = text.to_lowercase();

    let mut has_binding = false;
    let mut observable_binding = false;
    let mut long_sentences = 0;
    let mut noun_clusters = Vec::new();
    let mut weak_terms: BTreeMap<String, usize> = BTreeMap::new();

    for sentence in &sentences {
        let words: Vec<String> = sentence.split_whitespace().map(|w| w.to_string()).collect();
        if words.len() > MAX_SENTENCE_WORDS {
            long_sentences += 1;
        }
        let bare: Vec<String> = words.iter().map(|w| bare_word(w)).collect();
        let binding = bare.iter().any(|w| w == "must" || w == "shall");
        if binding {
            has_binding = true;
            if bare.iter().any(|w| OBSERVABLE_VERBS.contains(&w.as_str())) {
                observable_binding = true;
            }
        }
        for w in &bare {
            if WEAK_WORDS.contains(&w.as_str()) {
                *weak_terms.entry(w.clone()).or_default() += 1;
            }
        }
        noun_clusters.extend(find_noun_clusters(&words));
    }
    for phrase in WEAK_PHRASES {
        let n = count_phrase(&lower, phrase);
        if n > 0 {
            *weak_terms.entry(phrase.to_string()).or_default() += n;
        }
    }

    let has_acceptance = structured_acceptance || has_acceptance_marker(body) || observable_binding;

    let weak_count: usize = weak_terms.values().sum();
    let mut score: i32 = 100;
    if !has_binding {
        score -= 20;
    }
    score -= (5 * weak_count as i32).min(25);
    if !has_acceptance {
        score -= 15;
    }
    score -= (5 * long_sentences as i32).min(20);
    score -= (5 * noun_clusters.len() as i32).min(15);

    QualityReport {
        score: score.clamp(0, 100) as u8,
        has_binding,
        weak_terms,
        has_acceptance,
        long_sentences,
        noun_clusters,
    }
}

/// A line that introduces acceptance criteria or a given/when/then test.
fn has_acceptance_marker(body: &str) -> bool {
    body.lines().any(|line| {
        let l = line
            .trim_start_matches(|c: char| c.is_whitespace() || "#*-_>".contains(c))
            .to_lowercase();
        l.starts_with("acceptance")
            || l.starts_with("verification:")
            || l.starts_with("verify:")
            || l.starts_with("done when")
            || l.starts_with("test:")
            || l.starts_with("tests:")
            || (l.contains("given ") && l.contains(" when ") && l.contains(" then "))
    })
}

/// Remove fenced code blocks, inline code spans and URLs, which are not prose.
fn strip_code_and_urls(body: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            out.push('\n');
            continue;
        }
        if in_fence {
            out.push('\n');
            continue;
        }
        let mut in_tick = false;
        let mut cleaned = String::new();
        for c in line.chars() {
            if c == '`' {
                in_tick = !in_tick;
                // A dash: not a word, so it ends any noun run.
                cleaned.push_str(" — ");
                continue;
            }
            if !in_tick {
                cleaned.push(c);
            }
        }
        let words: Vec<&str> = cleaned
            .split(' ')
            .filter(|w| !(w.starts_with("http://") || w.starts_with("https://")))
            .collect();
        out.push_str(&words.join(" "));
        out.push('\n');
    }
    out
}

/// Split prose into sentences: at sentence-ending punctuation, blank lines and
/// list items.
fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, sentences: &mut Vec<String>| {
        if !current.trim().is_empty() {
            sentences.push(current.trim().to_string());
        }
        current.clear();
    };
    for line in text.lines() {
        let trimmed = line.trim();
        let is_item = trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || trimmed
                .split_once(". ")
                .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if trimmed.is_empty() || is_item || trimmed.starts_with('#') {
            flush(&mut current, &mut sentences);
        }
        for word in trimmed.split_whitespace() {
            current.push_str(word);
            current.push(' ');
            let ends = word.ends_with('.') || word.ends_with('!') || word.ends_with('?');
            // Don't split on abbreviations like "e.g." or "i.e.".
            let abbreviation = word.len() <= 5 && word.matches('.').count() >= 2;
            if ends && !abbreviation {
                flush(&mut current, &mut sentences);
            }
        }
        if trimmed.ends_with(':') {
            flush(&mut current, &mut sentences);
        }
    }
    flush(&mut current, &mut sentences);
    sentences
}

/// Lowercase a word and strip surrounding punctuation.
fn bare_word(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '/')
        .to_lowercase()
}

fn count_phrase(lower: &str, phrase: &str) -> usize {
    let mut count = 0;
    let mut start = 0;
    while let Some(pos) = lower[start..].find(phrase) {
        let abs = start + pos;
        let before_ok = abs == 0 || !lower.as_bytes()[abs - 1].is_ascii_alphanumeric();
        let end = abs + phrase.len();
        let after_ok = end >= lower.len() || !lower.as_bytes()[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            count += 1;
        }
        start = abs + phrase.len();
    }
    count
}

/// Likely nouns: alphabetic words that are not function words or common verbs,
/// not adverbs (-ly), past participles (-ed) or participles/gerunds (-ing).
fn is_noun_like(bare: &str) -> bool {
    bare.len() > 1
        && !bare.starts_with('-')
        && bare.chars().all(|c| c.is_alphabetic() || c == '-')
        && !NON_NOUNS.contains(&bare)
        && !bare.ends_with("ly")
        && !bare.ends_with("ed")
        && !bare.ends_with("ing")
}

/// Runs of `NOUN_CLUSTER_LEN` or more consecutive noun-like words, broken by
/// punctuation.
fn find_noun_clusters(words: &[String]) -> Vec<String> {
    let mut clusters = Vec::new();
    let mut run: Vec<String> = Vec::new();
    let close = |run: &mut Vec<String>, clusters: &mut Vec<String>| {
        if run.len() >= NOUN_CLUSTER_LEN {
            clusters.push(run.join(" "));
        }
        run.clear();
    };
    for word in words {
        let bare = bare_word(word);
        let punct_before = word.starts_with(|c: char| "(\"'[".contains(c));
        if punct_before {
            close(&mut run, &mut clusters);
        }
        if is_noun_like(&bare) {
            // In a real noun stack only the head (last) noun is plural, so an
            // -s word ends the run: it is either that head or a verb ("defines").
            let ends_in_s = bare.ends_with('s') && !bare.ends_with("ss") && !bare.ends_with("us");
            run.push(bare);
            if ends_in_s {
                close(&mut run, &mut clusters);
                continue;
            }
        } else {
            close(&mut run, &mut clusters);
            continue;
        }
        if word.ends_with(|c: char| ",;:.!?)\"']".contains(c)) {
            close(&mut run, &mut clusters);
        }
    }
    close(&mut run, &mut clusters);
    clusters
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_requirement_scores_100() {
        let r = assess(
            "The CLI must reject duplicate IDs.\n\nAcceptance: adding a duplicate ID exits with code 1.",
            false,
        );
        assert_eq!(r.score, 100, "{:?}", r);
        assert!(r.prose_findings().is_empty());
    }

    #[test]
    fn flags_missing_binding_and_weak_terms() {
        let r = assess("The tool should be fast and user-friendly.", false);
        assert!(!r.has_binding);
        assert_eq!(r.weak_terms.get("should"), Some(&1));
        assert!(r.weak_terms.contains_key("fast"));
        assert!(r.weak_terms.contains_key("user-friendly"));
        assert!(r.score < 60);
    }

    #[test]
    fn weak_phrases_are_counted() {
        let r = assess("Retry as needed and/or log it. It must work.", false);
        assert!(r.weak_terms.contains_key("as needed"));
        assert!(r.weak_terms.contains_key("and/or"));
    }

    #[test]
    fn acceptance_from_section_structured_tests_or_observable_must() {
        assert!(assess("Foo.\n\nAcceptance criteria:\n- it works", false).has_acceptance);
        assert!(assess("Foo.", true).has_acceptance);
        assert!(assess("The command must exit with code 2 on failure.", false).has_acceptance);
        assert!(!assess("The system must be good.", false).has_acceptance);
        assert!(assess("Given a lattice when I run lint then it passes.", false).has_acceptance);
    }

    #[test]
    fn long_sentences_counted() {
        let long = vec!["word"; 31].join(" ") + ".";
        let r = assess(&format!("{} It must exit.", long), false);
        assert_eq!(r.long_sentences, 1);
    }

    #[test]
    fn noun_cluster_detected_and_broken_by_function_words() {
        let r = assess("It must emit agent session context injection data.", false);
        assert_eq!(r.noun_clusters.len(), 1, "{:?}", r.noun_clusters);
        let r = assess("It must emit the context for the agent session.", false);
        assert!(r.noun_clusters.is_empty(), "{:?}", r.noun_clusters);
    }

    #[test]
    fn code_and_urls_are_ignored() {
        let r = assess(
            "It must print `should may might fast` per https://example.org/should-fast.\n```\nshould be fast\n```",
            false,
        );
        assert!(r.weak_terms.is_empty(), "{:?}", r.weak_terms);
    }

    #[test]
    fn abbreviations_do_not_split_sentences() {
        let r = assess(
            "It must list nodes, e.g. sources and theses, in order.",
            false,
        );
        assert!(r.has_binding);
        assert_eq!(r.long_sentences, 0);
    }
}

// Model identity: one name shown for one tag, and one tag resolved from a name.
//
// RC3's rule, kept: a base name is shown alone only when exactly one live tag
// has it (`qwen2.5-coder:3b` shows as `qwen2.5-coder`); when several tags share
// a base, every tag is shown in full, `:latest` included, because a list that
// says `m` twice is a list the user cannot choose from. The same mapping is
// used for loaded status, UI keys, configuration, the active selection and the
// agent's `local:` choices, so the name a user picks is always the name stored.
//
// Resolution is the inverse and never guesses: an explicit tag is matched
// exactly, a base name only against a unique live tag, and two or more matches
// are ambiguous — the caller answers 409 and asks for a fresh selection instead
// of silently taking the first tag.

/// Pairs each live tag with the name to show for it.
///
/// The input order is kept, and each pair is `(tag, shown)`: `shown` is the
/// part before `:` when that base belongs to exactly one tag, otherwise the
/// whole tag.
pub fn display_names(tags: &[String]) -> Vec<(String, String)> {
    tags.iter()
        .map(|tag| {
            let base = base_name(tag);
            let unique = tags.iter().filter(|other| base_name(other) == base).count() == 1;
            let shown = if unique { base } else { tag.as_str() };
            (tag.clone(), shown.to_string())
        })
        .collect()
}

/// The part of `tag` before the first `:`. A tag without a colon is its own
/// base name.
fn base_name(tag: &str) -> &str {
    tag.split_once(':').map_or(tag, |(base, _)| base)
}

/// What a requested name resolves to among the live tags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// The request was a live tag, matched exactly.
    Exact(String),
    /// The request was a base name with exactly one live tag.
    Unique(String),
    /// The request was a base name with several live tags: every candidate, in
    /// the live order. The caller refuses and asks for a fresh selection.
    Ambiguous(Vec<String>),
    /// Nothing live matches. Saved configuration stays readable; no mutation
    /// may proceed.
    Missing,
}

/// Resolves `requested` against the live `tags`: exact tag first, then a
/// unique base-name match, otherwise ambiguous or missing.
pub fn resolve(tags: &[String], requested: &str) -> Resolution {
    if tags.iter().any(|tag| tag == requested) {
        return Resolution::Exact(requested.to_string());
    }
    let matches: Vec<String> = tags
        .iter()
        .filter(|tag| base_name(tag) == requested)
        .cloned()
        .collect();
    match matches.len() {
        0 => Resolution::Missing,
        1 => Resolution::Unique(matches[0].clone()),
        _ => Resolution::Ambiguous(matches),
    }
}

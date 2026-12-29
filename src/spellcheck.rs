//! Zero-dependency inline spell checker.
//!
//! Loads the system English wordlist lazily on a background thread (`/usr/share/dict/words`,
//! falling back to `/usr/share/hunspell/en_US.dic`) together with the user's personal dictionary
//! (`~/.config/redsnout-editor/dictionary.txt`). Never blocks the UI thread and never marks words wrong
//! before the wordlist finishes loading.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

/// A word found in text, with its byte range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordSpan {
    pub range: Range<usize>,
    pub word: String,
}

#[derive(Default)]
struct DictState {
    words: HashSet<String>,
    user_words: HashSet<String>,
    ignored: HashSet<String>,
    loaded: bool,
}

/// Shared, thread-safe spell checker.
pub struct SpellChecker {
    state: Arc<RwLock<DictState>>,
    user_dict_path: Option<PathBuf>,
}

/// Common English contractions that some system wordlists omit.
const COMMON_CONTRACTIONS: &[&str] = &[
    "aren't",
    "can't",
    "couldn't",
    "didn't",
    "doesn't",
    "don't",
    "hadn't",
    "hasn't",
    "haven't",
    "he'd",
    "he'll",
    "he's",
    "i'd",
    "i'll",
    "i'm",
    "i've",
    "isn't",
    "it's",
    "let's",
    "mightn't",
    "mustn't",
    "shan't",
    "she'd",
    "she'll",
    "she's",
    "shouldn't",
    "that's",
    "there's",
    "they'd",
    "they'll",
    "they're",
    "they've",
    "wasn't",
    "we'd",
    "we'll",
    "we're",
    "we've",
    "weren't",
    "what's",
    "where's",
    "who's",
    "won't",
    "wouldn't",
    "you'd",
    "you'll",
    "you're",
    "you've",
];

/// The fewest words of three letters or more from which [`SpellChecker::is_english`] tells a
/// text's language.
const LANGUAGE_SAMPLE: usize = 12;

static GLOBAL: OnceLock<SpellChecker> = OnceLock::new();

impl SpellChecker {
    /// Returns the process-wide spell checker, starting background dictionary loading on first
    /// access.
    pub fn global() -> &'static Self {
        GLOBAL.get_or_init(Self::new_system)
    }

    /// Creates a spell checker backed by the system wordlist and `~/.config/redsnout-editor/dictionary.txt`,
    /// loading asynchronously on a background thread.
    fn new_system() -> Self {
        let state = Arc::new(RwLock::new(DictState::default()));
        let user_dict_path = user_dictionary_path();
        let bg_state = Arc::clone(&state);
        let bg_user_path = user_dict_path.clone();
        std::thread::spawn(move || {
            let mut words = load_system_words();
            for &c in COMMON_CONTRACTIONS {
                words.insert(c.to_owned());
            }
            let user_words = bg_user_path
                .as_deref()
                .map(load_user_words)
                .unwrap_or_default();
            if let Ok(mut guard) = bg_state.write() {
                guard.words = words;
                guard.user_words.extend(user_words);
                guard.loaded = true;
            }
        });
        Self {
            state,
            user_dict_path,
        }
    }

    /// Creates a deterministic, immediately-loaded spell checker from an explicit word list
    /// (and optional user dictionary file path). Useful for unit tests.
    #[cfg(test)]
    pub fn from_words<I, S>(words: I, user_dict_path: Option<PathBuf>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut dict = HashSet::new();
        for w in words {
            dict.insert(normalize(w.as_ref()));
        }
        for &c in COMMON_CONTRACTIONS {
            dict.insert(c.to_owned());
        }
        let user_words = user_dict_path
            .as_deref()
            .map(load_user_words)
            .unwrap_or_default();
        let state = DictState {
            words: dict,
            user_words,
            ignored: HashSet::new(),
            loaded: true,
        };
        Self {
            state: Arc::new(RwLock::new(state)),
            user_dict_path,
        }
    }

    /// Whether the background dictionary has finished loading.
    pub fn is_loaded(&self) -> bool {
        self.state.read().is_ok_and(|g| g.loaded)
    }

    /// Returns `true` when `word` is considered correctly spelled (or the dictionary has not
    /// loaded yet, or `word` is a short acronym / number / single character).
    pub fn is_correct(&self, word: &str) -> bool {
        if word.chars().count() <= 1 {
            return true;
        }
        // Skip words containing digits or short ALL-CAPS acronyms (e.g. "PDF", "GTK", "USA").
        if word.chars().any(|c| c.is_ascii_digit()) {
            return true;
        }
        if word.chars().count() <= 4 && word.chars().all(|c| c.is_uppercase()) {
            return true;
        }
        let Ok(guard) = self.state.read() else {
            return true;
        };
        if !guard.loaded || guard.words.is_empty() {
            return true;
        }
        let norm = normalize(word);
        if accepts(&guard, &norm) {
            return true;
        }
        // Accented spelling ("naïve", "résumé"): accept it when the accent-free form is a word.
        let plain = strip_accents(&norm);
        plain != norm && accepts(&guard, &plain)
    }

    /// Whether `text` reads as English, the only language the dictionary knows: `None` when it
    /// has too few words to tell or the dictionary is not loaded yet. Text in another language
    /// (a page of a Turkish school book) has most of its words unknown; English with typos, names
    /// and terms still has most of them known.
    pub fn is_english(&self, text: &str) -> Option<bool> {
        if !self.is_loaded() {
            return None;
        }
        // Short words and words with digits say little: many languages share them, and the
        // checker passes them anyway.
        let words: Vec<String> = tokenize(text)
            .into_iter()
            .map(|span| span.word)
            .filter(|w| {
                w.chars().filter(|c| c.is_alphabetic()).count() >= 3
                    && !w.chars().any(|c| c.is_ascii_digit())
            })
            .collect();
        if words.len() < LANGUAGE_SAMPLE {
            return None;
        }
        let known = words.iter().filter(|w| self.is_correct(w)).count();
        Some(known * 2 >= words.len())
    }

    /// Returns all misspelled words in `text`, in order of appearance.
    pub fn misspelled_spans(&self, text: &str) -> Vec<WordSpan> {
        if !self.is_loaded() {
            return Vec::new();
        }
        tokenize(text)
            .into_iter()
            .filter(|span| !self.is_correct(&span.word))
            .collect()
    }

    /// Ignores `word` for the remainder of this session.
    pub fn ignore(&self, word: &str) {
        let norm = normalize(word);
        if norm.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.state.write() {
            guard.ignored.insert(norm);
        }
    }

    /// Adds `word` to the user's personal dictionary and persists it to disk.
    pub fn add_to_dictionary(&self, word: &str) {
        let norm = normalize(word);
        if norm.is_empty() {
            return;
        }
        let inserted = match self.state.write() {
            Ok(mut guard) => guard.user_words.insert(norm.clone()),
            Err(_) => false,
        };
        if inserted && let Some(path) = &self.user_dict_path {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(file, "{norm}");
            }
        }
    }

    /// Returns up to `max` spelling suggestions for `word`, preserving the input's casing style.
    pub fn suggestions(&self, word: &str, max: usize) -> Vec<String> {
        if max == 0 || word.is_empty() {
            return Vec::new();
        }
        let Ok(guard) = self.state.read() else {
            return Vec::new();
        };
        if !guard.loaded || guard.words.is_empty() {
            return Vec::new();
        }
        let norm = normalize(word);
        let mut results: Vec<(usize, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        // 1. Fast edit-distance 1 generation (deletes, transposes, replaces, inserts).
        let chars: Vec<char> = norm.chars().collect();
        let mut try_candidate = |cand: String, dist: usize| {
            if !seen.contains(&cand) && lookup(&guard, &cand) {
                seen.insert(cand.clone());
                results.push((dist, cand));
            }
        };

        // Deletions
        for i in 0..chars.len() {
            let mut s = String::with_capacity(norm.len());
            for (j, &c) in chars.iter().enumerate() {
                if j != i {
                    s.push(c);
                }
            }
            try_candidate(s, 1);
        }
        // Adjacent transpositions
        for i in 0..chars.len().saturating_sub(1) {
            if chars[i] == chars[i + 1] {
                continue;
            }
            let mut v = chars.clone();
            v.swap(i, i + 1);
            let s: String = v.into_iter().collect();
            try_candidate(s, 1);
        }
        // Substitutions (ASCII letters + apostrophe)
        for i in 0..chars.len() {
            for ch in ('a'..='z').chain(std::iter::once('\'')) {
                if chars[i] == ch {
                    continue;
                }
                let mut v = chars.clone();
                v[i] = ch;
                let s: String = v.into_iter().collect();
                try_candidate(s, 1);
            }
        }
        // Insertions
        for i in 0..=chars.len() {
            for ch in ('a'..='z').chain(std::iter::once('\'')) {
                let mut v = Vec::with_capacity(chars.len() + 1);
                v.extend_from_slice(&chars[..i]);
                v.push(ch);
                v.extend_from_slice(&chars[i..]);
                let s: String = v.into_iter().collect();
                try_candidate(s, 1);
            }
        }

        // 2. If fewer than `max` edit-1 matches were found, scan for edit-distance 2 matches.
        if results.len() < max && chars.len() >= 2 && chars.len() <= 24 {
            let target_len = chars.len();
            let first = chars[0];
            let mut edit2: Vec<(usize, String)> = Vec::new();
            for dict_word in guard.words.iter().chain(guard.user_words.iter()) {
                if seen.contains(dict_word) {
                    continue;
                }
                let wlen = dict_word.chars().count();
                if wlen.abs_diff(target_len) > 2 {
                    continue;
                }
                let d = damerau_levenshtein_bounded(&chars, dict_word, 2);
                if d <= 2 {
                    // Prefer candidates that share the first letter.
                    let penalty = usize::from(!dict_word.starts_with(first));
                    edit2.push((d * 2 + penalty, dict_word.clone()));
                }
            }
            edit2.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (_, w) in edit2 {
                if seen.insert(w.clone()) {
                    results.push((2, w));
                    if results.len() >= max * 3 {
                        break;
                    }
                }
            }
        }

        // Prefer matching first letter and shorter edit distance.
        let first_char = chars.first().copied();
        results.sort_by(|(da, wa), (db, wb)| {
            da.cmp(db)
                .then_with(|| {
                    let fa = wa.chars().next() == first_char;
                    let fb = wb.chars().next() == first_char;
                    fb.cmp(&fa)
                })
                .then_with(|| wa.cmp(wb))
        });
        results.truncate(max);
        results
            .into_iter()
            .map(|(_, w)| match_casing(word, &w))
            .collect()
    }
}

/// The lookup rules for one lowercase word: the word itself, a possessive stem, or a hyphenated
/// compound whose parts are all words.
fn accepts(state: &DictState, norm: &str) -> bool {
    if lookup(state, norm) {
        return true;
    }
    // Possessive / contraction stem check ("Redsnout's" -> "redsnout").
    if let Some(stem) = norm.strip_suffix("'s")
        && lookup(state, stem)
    {
        return true;
    }
    // Hyphenated compound words: valid if every non-empty part is valid.
    if norm.contains('-') {
        let parts: Vec<&str> = norm.split('-').filter(|p| !p.is_empty()).collect();
        if !parts.is_empty()
            && parts
                .iter()
                .all(|p| p.chars().count() <= 1 || lookup(state, p))
        {
            return true;
        }
    }
    false
}

/// Accent table: (combining mark, base letters, precomposed letters), same order in both strings.
const ACCENTS: &[(char, &str, &str)] = &[
    ('\u{300}', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
    ('\u{301}', "aeiouyAEIOUYcnszCNSZ", "áéíóúýÁÉÍÓÚÝćńśźĆŃŚŹ"),
    ('\u{302}', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
    ('\u{303}', "anoiuANOIU", "ãñõĩũÃÑÕĨŨ"),
    ('\u{304}', "aeiouAEIOU", "āēīōūĀĒĪŌŪ"),
    ('\u{306}', "aegiuAEGIU", "ăĕğĭŭĂĔĞĬŬ"),
    ('\u{307}', "cegzCEGZI", "ċėġżĊĖĠŻİ"),
    ('\u{308}', "aeiouyAEIOUY", "äëïöüÿÄËÏÖÜŸ"),
    ('\u{30A}', "auAU", "åůÅŮ"),
    ('\u{30B}', "ouOU", "őűŐŰ"),
    ('\u{30C}', "cszerndtCSZERNDT", "čšžěřňďťČŠŽĚŘŇĎŤ"),
    ('\u{327}', "cCsS", "çÇşŞ"),
    ('\u{328}', "aeiuAEIU", "ąęįųĄĘĮŲ"),
];

/// For an accent character (spacing or combining), the combining mark it stands for and whether
/// it is a spacing one (TeX writes those BEFORE their letter, Unicode combining marks come after).
fn accent_key(c: char) -> Option<(char, bool)> {
    let spacing = match c {
        '\u{a8}' => '\u{308}',
        '\u{b4}' => '\u{301}',
        '\u{2cb}' | '`' => '\u{300}',
        '\u{2c6}' => '\u{302}',
        '\u{2dc}' => '\u{303}',
        '\u{af}' => '\u{304}',
        '\u{2d8}' => '\u{306}',
        '\u{2d9}' => '\u{307}',
        '\u{2da}' => '\u{30a}',
        '\u{b8}' => '\u{327}',
        '\u{2db}' => '\u{328}',
        '\u{2c7}' => '\u{30c}',
        '\u{2dd}' => '\u{30b}',
        '\u{300}'..='\u{36f}' => return Some((c, false)),
        _ => return None,
    };
    Some((spacing, true))
}

/// `base` carrying the accent `mark`; a dotless i or j becomes i or j first. An accent with no
/// table entry is dropped.
fn compose_accent(base: char, mark: char) -> char {
    let base = match base {
        '\u{131}' => 'i',
        '\u{237}' => 'j',
        b => b,
    };
    for (m, bases, composed) in ACCENTS {
        if *m == mark
            && let Some(pos) = bases.chars().position(|b| b == base)
            && let Some(r) = composed.chars().nth(pos)
        {
            return r;
        }
    }
    base
}

/// The word without its accents ("naïve" -> "naive", dotless "ı" -> "i").
fn strip_accents(word: &str) -> String {
    word.chars()
        .map(|c| {
            if c == '\u{131}' {
                return 'i';
            }
            if c.is_ascii() {
                return c;
            }
            for (_, bases, composed) in ACCENTS {
                if let Some(pos) = composed.chars().position(|r| r == c)
                    && let Some(b) = bases.chars().nth(pos)
                {
                    return b;
                }
            }
            c
        })
        .collect()
}

/// Writes a run of word text with its spacing accents (placed before the letter) and combining
/// marks (placed after it) folded into precomposed letters.
fn compose_word(raw: &str) -> String {
    let mut out: Vec<char> = Vec::new();
    let mut pending: Option<char> = None;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match accent_key(c) {
            Some((mark, true)) => pending = Some(mark),
            Some((mark, false)) => {
                if let Some(last) = out.last_mut() {
                    *last = compose_accent(*last, mark);
                }
            }
            None => {
                match pending.take() {
                    // An acute or grave between two letters that cannot carry it is an
                    // apostrophe ("don´t").
                    Some(mark)
                        if matches!(mark, '\u{300}' | '\u{301}')
                            && out.last().is_some_and(|l| l.is_alphabetic())
                            && c.is_alphabetic()
                            && (compose_accent(c, mark) == c
                                // "it´s": a final s after the accent is the possessive.
                                || (matches!(c, 's' | 'S')
                                    && chars.peek().is_none_or(|n| !n.is_alphabetic()))) =>
                    {
                        out.push('\'');
                        out.push(c);
                    }
                    Some(mark) => out.push(compose_accent(c, mark)),
                    None => out.push(c),
                }
            }
        }
    }
    out.into_iter().collect()
}

fn lookup(state: &DictState, norm: &str) -> bool {
    state.words.contains(norm) || state.user_words.contains(norm) || state.ignored.contains(norm)
}

fn normalize(word: &str) -> String {
    word.chars()
        .map(|c| match c {
            '\u{2019}' | '\u{2018}' => '\'',
            _ => c,
        })
        .collect::<String>()
        .to_lowercase()
}

/// Applies the capitalization pattern of `template` (ALL CAPS, Title Case, or lowercase) to
/// `suggestion`.
fn match_casing(template: &str, suggestion: &str) -> String {
    let mut chars = template.chars();
    let Some(first) = chars.next() else {
        return suggestion.to_owned();
    };
    let rest: Vec<char> = chars.collect();
    if first.is_uppercase()
        && !rest.is_empty()
        && rest.iter().all(|c| !c.is_alphabetic() || c.is_uppercase())
    {
        suggestion.to_uppercase()
    } else if first.is_uppercase() {
        let mut s_chars = suggestion.chars();
        match s_chars.next() {
            Some(c) => c.to_uppercase().collect::<String>() + s_chars.as_str(),
            None => String::new(),
        }
    } else {
        suggestion.to_owned()
    }
}

/// Splits `text` into word spans (runs of alphabetic characters, internal apostrophes, or
/// hyphens). Strips leading/trailing punctuation and skips URLs/emails.
pub fn tokenize(text: &str) -> Vec<WordSpan> {
    let mut spans = Vec::new();
    let is_word_char = |c: char| {
        c.is_alphabetic() || c == '\'' || c == '\u{2019}' || c == '-' || c.is_ascii_digit()
    };
    // A spacing accent or combining mark belongs to a word when it touches one of its letters.
    // A backtick counts only when a letter follows it.
    let is_accent_at = |i: usize, c: char| {
        accent_key(c).is_some()
            && (c != '`'
                || text[i + 1..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphabetic))
    };

    // Walk whitespace-separated chunks first so entire URLs and email addresses are skipped.
    let mut chunk_start = 0;
    let bytes = text.as_bytes();
    while chunk_start < bytes.len() {
        let ch = text[chunk_start..]
            .chars()
            .next()
            .expect("valid utf-8 boundary");
        if ch.is_whitespace() {
            chunk_start += ch.len_utf8();
            continue;
        }
        let mut chunk_end = chunk_start;
        while chunk_end < bytes.len() {
            let c = text[chunk_end..]
                .chars()
                .next()
                .expect("valid utf-8 boundary");
            if c.is_whitespace() {
                break;
            }
            chunk_end += c.len_utf8();
        }
        let chunk = &text[chunk_start..chunk_end];
        if chunk.contains("://") || chunk.contains('@') || chunk.starts_with("www.") {
            chunk_start = chunk_end;
            continue;
        }
        let mut i = chunk_start;
        while i < chunk_end {
            let c = text[i..].chars().next().expect("valid utf-8 boundary");
            if !(is_word_char(c) || is_accent_at(i, c)) {
                i += c.len_utf8();
                continue;
            }
            let start = i;
            while i < chunk_end {
                let nc = text[i..].chars().next().expect("valid utf-8 boundary");
                if is_word_char(nc) || is_accent_at(i, nc) {
                    i += nc.len_utf8();
                } else {
                    break;
                }
            }
            let mut slice_start = start;
            let mut slice_end = i;
            while slice_start < slice_end {
                let tc = text[slice_start..slice_end]
                    .chars()
                    .next()
                    .expect("non-empty");
                if tc == '\''
                    || tc == '\u{2019}'
                    || tc == '-'
                    || accent_key(tc) == Some((tc, false))
                {
                    slice_start += tc.len_utf8();
                } else {
                    break;
                }
            }
            while slice_end > slice_start {
                let tc = text[slice_start..slice_end]
                    .chars()
                    .next_back()
                    .expect("non-empty");
                if tc == '\''
                    || tc == '\u{2019}'
                    || tc == '-'
                    || accent_key(tc).is_some_and(|(_, spacing)| spacing)
                {
                    slice_end -= tc.len_utf8();
                } else {
                    break;
                }
            }
            if slice_start < slice_end {
                let word = &text[slice_start..slice_end];
                if word.chars().any(char::is_alphabetic) {
                    spans.push(WordSpan {
                        range: slice_start..slice_end,
                        word: compose_word(word),
                    });
                }
            }
        }
        chunk_start = chunk_end;
    }
    spans
}

/// Optimal string alignment (Damerau-Levenshtein) distance, returning `max_dist + 1` as soon as
/// the distance is guaranteed to exceed `max_dist`.
fn damerau_levenshtein_bounded(a: &[char], b_str: &str, max_dist: usize) -> usize {
    let b: Vec<char> = b_str.chars().collect();
    let n = a.len();
    let m = b.len();
    if n.abs_diff(m) > max_dist {
        return max_dist + 1;
    }
    let mut prev2 = vec![0usize; m + 1];
    let mut prev1: Vec<usize> = (0..=m).collect();
    let mut curr = vec![0usize; m + 1];

    for i in 1..=n {
        curr[0] = i;
        let mut row_min = i;
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut val = (prev1[j] + 1).min(curr[j - 1] + 1).min(prev1[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                val = val.min(prev2[j - 2] + 1);
            }
            curr[j] = val;
            row_min = row_min.min(val);
        }
        if row_min > max_dist {
            return max_dist + 1;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut curr);
    }
    prev1[m]
}

fn user_dictionary_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("redsnout-editor").join("dictionary.txt"))
}

fn load_user_words(path: &Path) -> HashSet<String> {
    let Ok(file) = fs::File::open(path) else {
        return HashSet::new();
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .map(|l| normalize(l.trim()))
        .filter(|l| !l.is_empty())
        .collect()
}

fn load_system_words() -> HashSet<String> {
    for candidate in ["/usr/share/dict/words", "/usr/share/dict/american-english"] {
        if let Ok(file) = fs::File::open(candidate) {
            let mut set = HashSet::with_capacity(110_000);
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                let w = line.trim();
                if !w.is_empty() {
                    set.insert(normalize(w));
                }
            }
            if !set.is_empty() {
                return set;
            }
        }
    }
    // Fallback: Hunspell en_US.dic (first line is count, entries may have "/flags").
    for candidate in [
        "/usr/share/hunspell/en_US.dic",
        "/usr/share/hunspell/en_GB.dic",
    ] {
        if let Ok(file) = fs::File::open(candidate) {
            let mut set = HashSet::with_capacity(60_000);
            for (idx, line) in BufReader::new(file)
                .lines()
                .map_while(Result::ok)
                .enumerate()
            {
                if idx == 0 && line.trim().chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                let word = line.split('/').next().unwrap_or("").trim();
                if !word.is_empty() {
                    set.insert(normalize(word));
                }
            }
            if !set.is_empty() {
                return set;
            }
        }
    }
    HashSet::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_checker() -> SpellChecker {
        SpellChecker::from_words(
            [
                "hello",
                "world",
                "document",
                "receive",
                "separate",
                "the",
                "quick",
                "brown",
                "fox",
                "jumps",
                "over",
                "lazy",
                "dog",
                "well",
                "known",
                "apple",
                "application",
            ],
            None,
        )
    }

    #[test]
    fn tokenizes_words_with_apostrophes_and_skips_punctuation() {
        let spans = tokenize("Hello, don't stop! Visit https://example.com or a@b.com.");
        let words: Vec<&str> = spans.iter().map(|s| s.word.as_str()).collect();
        assert_eq!(words, vec!["Hello", "don't", "stop", "Visit", "or"]);
        assert_eq!(&"Hello, don't stop!"[spans[1].range.clone()], "don't");
    }

    #[test]
    fn checks_correct_misspelled_contractions_acronyms_and_hyphens() {
        let sp = test_checker();
        assert!(sp.is_correct("Hello"));
        assert!(sp.is_correct("world"));
        assert!(sp.is_correct("don't"));
        assert!(sp.is_correct("don\u{2019}t"));
        assert!(sp.is_correct("document's"));
        assert!(sp.is_correct("well-known"));
        assert!(sp.is_correct("PDF"));
        assert!(sp.is_correct("2026"));
        assert!(!sp.is_correct("helo"));
        assert!(!sp.is_correct("recieve"));
        assert!(!sp.is_correct("seperate"));
    }

    #[test]
    fn tex_spacing_accent_before_dotless_i_is_one_composed_word() {
        let text = "this na\u{a8}\u{131}ve strategy";
        let spans = tokenize(text);
        let words: Vec<&str> = spans.iter().map(|s| s.word.as_str()).collect();
        assert_eq!(words, vec!["this", "na\u{ef}ve", "strategy"]);
        assert_eq!(&text[spans[1].range.clone()], "na\u{a8}\u{131}ve");
    }

    #[test]
    fn combining_marks_and_precomposed_letters_tokenize_as_one_word() {
        let spans = tokenize("nai\u{308}ve");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].word, "na\u{ef}ve");
        assert_eq!(spans[0].range, 0.."nai\u{308}ve".len());
        let spans = tokenize("caf\u{e9}");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].word, "caf\u{e9}");
    }

    #[test]
    fn a_lone_accent_is_not_a_word() {
        let spans = tokenize("a \u{a8} b \u{b4}");
        let words: Vec<&str> = spans.iter().map(|s| s.word.as_str()).collect();
        assert!(words.iter().all(|w| w.chars().any(char::is_alphabetic)));
        assert_eq!(words, vec!["a", "b"]);
    }

    #[test]
    fn accented_words_are_correct_when_the_accent_free_form_is() {
        let sp = SpellChecker::from_words(["naive", "cafe", "the"], None);
        assert!(sp.is_correct("na\u{ef}ve"));
        assert!(sp.is_correct("Na\u{ef}ve"));
        assert!(sp.is_correct("caf\u{e9}"));
        let composed = &tokenize("na\u{a8}\u{131}ve")[0].word;
        assert!(sp.is_correct(composed));
        assert!(!sp.is_correct("na\u{ef}vx"));
        let bad = sp.misspelled_spans("the na\u{a8}\u{131}ve na\u{a8}\u{131}vx");
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].word, "na\u{ef}vx");
    }

    #[test]
    fn acute_accent_used_as_apostrophe_between_letters() {
        let sp = test_checker();
        let text = "don\u{b4}t";
        let spans = tokenize(text);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].word, "don't");
        assert_eq!(spans[0].range, 0..text.len());
        assert!(sp.is_correct(&spans[0].word));
        let spans = tokenize("it\u{b4}s");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].word, "it's");
        assert!(SpellChecker::from_words(["it"], None).is_correct(&spans[0].word));
        // Real accents still compose.
        assert_eq!(tokenize("caf\u{b4}e")[0].word, "caf\u{e9}");
    }

    #[test]
    fn tells_english_text_from_text_in_another_language() {
        let checker = SpellChecker::from_words(
            [
                "the", "quick", "brown", "fox", "jumps", "over", "lazy", "dog", "and", "runs",
                "into", "forest", "where", "trees", "grow", "tall", "every", "year",
            ],
            None,
        );
        // English with a few typos and a name is still English.
        let english = "The quick brown fox jumps over the lazy dog and runs into the forest \
                       where tall trees grow every yeer, said Hazel to the qiuck dog.";
        assert_eq!(checker.is_english(english), Some(true));
        let turkish = "Ey Türk gençliği! Birinci vazifen, Türk istiklâlini, Türk \
                       Cumhuriyetini, ilelebet muhafaza ve müdafaa etmektir. Mevcudiyetinin \
                       ve istikbalinin yegâne temeli budur.";
        assert_eq!(checker.is_english(turkish), Some(false));
        // A few words, misspelled or not, are too few to tell.
        assert_eq!(checker.is_english("teh qiuck borwn fox"), None);
        assert_eq!(checker.is_english("Ey Türk gençliği"), None);
    }

    #[test]
    fn finds_misspelled_spans_with_exact_byte_ranges() {
        let sp = test_checker();
        let text = "The quik brown fxx jumps.";
        let bad = sp.misspelled_spans(text);
        let found: Vec<&str> = bad.iter().map(|s| &text[s.range.clone()]).collect();
        assert_eq!(found, vec!["quik", "fxx"]);
    }

    #[test]
    fn suggests_edit_distance_one_and_two_preserving_casing() {
        let sp = test_checker();
        let s1 = sp.suggestions("recieve", 5);
        assert!(s1.contains(&"receive".to_owned()), "got {s1:?}");

        let s2 = sp.suggestions("Helo", 5);
        assert_eq!(s2.first().map(String::as_str), Some("Hello"));

        let s3 = sp.suggestions("WRD", 5);
        assert!(s3.contains(&"WORLD".to_owned()), "got {s3:?}");

        let s4 = sp.suggestions("documnt", 5);
        assert_eq!(s4.first().map(String::as_str), Some("document"));
    }

    #[test]
    fn ignore_and_user_dictionary_persist_and_reload() {
        let tmp = std::env::temp_dir().join(format!(
            "redsnout-editor-spell-test-{}.txt",
            std::process::id()
        ));
        let _ = fs::remove_file(&tmp);

        let sp = SpellChecker::from_words(["hello"], Some(tmp.clone()));
        assert!(!sp.is_correct("Redsnout"));
        sp.ignore("Redsnout");
        assert!(sp.is_correct("Redsnout"));

        assert!(!sp.is_correct("Pdfcraft"));
        sp.add_to_dictionary("Pdfcraft");
        assert!(sp.is_correct("Pdfcraft"));

        // Reload in a fresh checker: user dictionary word persists, ignored word does not.
        let reloaded = SpellChecker::from_words(["hello"], Some(tmp.clone()));
        assert!(reloaded.is_correct("Pdfcraft"));
        assert!(!reloaded.is_correct("Redsnout"));

        let _ = fs::remove_file(&tmp);
    }
}

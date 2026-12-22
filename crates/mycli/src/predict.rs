//! Typing predictions: the rest of the word being typed, in grey.
//!
//! Entirely local. A model of common English (`data/words.bin.gz`, counts of
//! words, pairs and triples, see `tools/build-words.py`) is combined with the
//! user's own earlier prompts, which are read from the prompt history at start.
//! Nothing else is stored and nothing is sent anywhere.

use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

/// Show a word when it is at least this likely among all that fit.
const SURE_ENOUGH: f64 = 0.35;
/// How much text each level needs to outweigh the one below it.
const PAIR_PRIOR: f64 = 150.0;
const TRIPLE_PRIOR: f64 = 40.0;
const OWN_PRIOR: f64 = 4000.0;
const OWN_CONTEXT_PRIOR: f64 = 2.0;
/// Prompts longer than this are mostly pasted text.
const TYPED: usize = 1000;

/// `(first follower, number of followers, sum of their counts)`
type Span = (u32, u32, u32);

struct English {
    text: String,
    ends: Vec<u32>,
    counts: Vec<u32>,
    total: f64,
    pairs: HashMap<u32, Span>,
    triples: HashMap<(u32, u32), Span>,
    /// Word and count, ascending by word within a span.
    followers: Vec<(u32, u32)>,
}

impl English {
    fn load() -> Option<Self> {
        let mut data = Vec::new();
        flate2::read::GzDecoder::new(&include_bytes!("../data/words.bin.gz")[..]).read_to_end(&mut data).ok()?;
        let mut data = data.strip_prefix(b"MYW1")?;
        let mut english = English { text: String::new(), ends: Vec::new(), counts: Vec::new(), total: 0.0,
            pairs: HashMap::new(), triples: HashMap::new(), followers: Vec::new() };
        for _ in 0..number(&mut data)? {
            let len = number(&mut data)? as usize;
            english.text.push_str(std::str::from_utf8(data.get(..len)?).ok()?);
            data = &data[len..];
            english.ends.push(english.text.len() as u32);
            let count = number(&mut data)?;
            english.counts.push(count);
            english.total += f64::from(count);
        }
        let mut first = 0;
        for _ in 0..number(&mut data)? {
            first += number(&mut data)?;
            let span = english.span(&mut data)?;
            english.pairs.insert(first, span);
        }
        first = 0;
        for _ in 0..number(&mut data)? {
            first += number(&mut data)?;
            let second = number(&mut data)?;
            let span = english.span(&mut data)?;
            english.triples.insert((first, second), span);
        }
        Some(english)
    }

    fn span(&mut self, data: &mut &[u8]) -> Option<Span> {
        let (start, len) = (self.followers.len() as u32, number(data)?);
        let (mut word, mut sum) = (0, 0u32);
        for _ in 0..len {
            word += number(data)?;
            let count = number(data)?;
            sum = sum.saturating_add(count);
            self.followers.push((word, count));
        }
        Some((start, len, sum))
    }

    fn word(&self, id: u32) -> &str {
        let id = id as usize;
        &self.text[if id == 0 { 0 } else { self.ends[id - 1] as usize }..self.ends[id] as usize]
    }

    /// The first word that is not less than `word`.
    fn lower_bound(&self, word: &str) -> u32 {
        let (mut low, mut high) = (0, self.ends.len() as u32);
        while low < high {
            let middle = (low + high) / 2;
            if self.word(middle) < word { low = middle + 1 } else { high = middle }
        }
        low
    }

    fn id(&self, word: &str) -> Option<u32> {
        let id = self.lower_bound(word);
        ((id as usize) < self.ends.len() && self.word(id) == word).then_some(id)
    }

    fn follows(&self, span: Option<Span>, word: u32) -> (f64, f64) {
        let Some((start, len, sum)) = span else { return (0.0, 0.0) };
        let list = &self.followers[start as usize..(start + len) as usize];
        let count = list.binary_search_by_key(&word, |(word, _)| *word).map_or(0, |at| list[at].1);
        (count.into(), sum.into())
    }
}

fn number(data: &mut &[u8]) -> Option<u32> {
    let (mut value, mut shift) = (0u32, 0);
    loop {
        let (byte, rest) = data.split_first()?;
        *data = rest;
        value |= u32::from(byte & 127) << shift;
        if byte & 128 == 0 { return Some(value); }
        shift += 7;
        if shift > 28 { return None; }
    }
}

/// Counts of the words that followed some context.
#[derive(Default)]
struct Counts { words: BTreeMap<String, u32>, total: f64 }
impl Counts {
    fn add(&mut self, word: &str) { *self.words.entry(word.into()).or_default() += 1; self.total += 1.0; }
    fn get(&self, word: &str) -> f64 { self.words.get(word).copied().unwrap_or(0).into() }
}

struct Model {
    english: English,
    own: Counts,
    own_pairs: HashMap<String, Counts>,
    own_triples: HashMap<(String, String), Counts>,
}

impl Model {
    fn new() -> Option<Self> {
        Some(Self { english: English::load()?, own: Counts::default(), own_pairs: HashMap::new(), own_triples: HashMap::new() })
    }

    fn learn(&mut self, prompt: &str) {
        if prompt.starts_with('/') || prompt.len() > TYPED { return; }
        for run in runs(prompt) {
            for (at, word) in run.iter().enumerate() {
                self.own.add(word);
                if at > 0 { self.own_pairs.entry(run[at - 1].clone()).or_default().add(word); }
                if at > 1 { self.own_triples.entry((run[at - 2].clone(), run[at - 1].clone())).or_default().add(word); }
            }
        }
    }

    /// The rest of the last word in `line`.
    fn complete(&self, line: &str) -> Option<String> {
        let (before, typed) = context(line)?;
        let prefix = typed.to_lowercase();
        let english = &self.english;
        let last = before.last();
        let previous = (before.len() > 1).then(|| &before[before.len() - 2]);
        let last_id = last.and_then(|word| english.id(word));
        let pairs = last_id.and_then(|id| english.pairs.get(&id).copied());
        let triples = previous.and_then(|word| english.id(word)).zip(last_id).and_then(|key| english.triples.get(&key).copied());
        let own_pairs = last.and_then(|word| self.own_pairs.get(word));
        let own_triples = previous.zip(last).and_then(|(a, b)| self.own_triples.get(&(a.clone(), b.clone())));

        let chance = |word: &str, id: Option<u32>| {
            let mut p = id.map_or(0.0, |id| {
                let one = f64::from(english.counts[id as usize]) / english.total;
                let (count, sum) = english.follows(pairs, id);
                let two = (count + PAIR_PRIOR * one) / (sum + PAIR_PRIOR);
                let (count, sum) = english.follows(triples, id);
                (count + TRIPLE_PRIOR * two) / (sum + TRIPLE_PRIOR)
            });
            p = (self.own.get(word) + OWN_PRIOR * p) / (self.own.total + OWN_PRIOR);
            for counts in [own_pairs, own_triples].into_iter().flatten() {
                p = (counts.get(word) + OWN_CONTEXT_PRIOR * p) / (counts.total + OWN_CONTEXT_PRIOR);
            }
            p
        };

        let (mut best, mut best_chance, mut sum) = (None, 0.0, 0.0);
        let mut consider = |word: &str, id: Option<u32>| {
            let p = chance(word, id);
            sum += p;
            if word.len() > prefix.len() && p > best_chance { best = Some(word.to_string()); best_chance = p; }
        };
        for id in english.lower_bound(&prefix)..english.ends.len() as u32 {
            let word = english.word(id);
            if !word.starts_with(&prefix) { break; }
            consider(word, Some(id));
        }
        for (word, count) in self.own.words.range(prefix.clone()..).take_while(|(word, _)| word.starts_with(&prefix)) {
            // Once may be a typing mistake, or a secret.
            if *count > 1 && word.len() > 2 && english.id(word).is_none() { consider(word, None); }
        }
        let rest = best?[prefix.len()..].to_string();
        // Accepting takes a key too, so a single letter saves nothing.
        if rest.len() < 2 || best_chance < SURE_ENOUGH * sum { return None; }
        let shouting = typed.len() > 1 && typed.chars().all(|c| !c.is_lowercase());
        Some(if shouting { rest.to_uppercase() } else { rest })
    }
}

/// A word of letters, with apostrophes inside.
fn is_word(text: &str) -> bool {
    text.split('\'').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphabetic()))
}

/// Split into words that directly follow each other. Paths, code, numbers and
/// the end of a sentence separate them.
fn runs(text: &str) -> Vec<Vec<String>> {
    let mut runs = vec![Vec::new()];
    for token in text.replace('’', "'").split_whitespace() {
        let bare = token.trim_start_matches(['"', '\'', '(']).trim_end_matches(['"', '\'', ')', ',', '.', '!', '?', ':', ';']);
        if is_word(bare) && bare.len() < 25 {
            if let Some(run) = runs.last_mut() { run.push(bare.to_lowercase()); }
        } else {
            runs.push(Vec::new());
        }
        if token.ends_with(['.', '!', '?', ':', ';', ')']) { runs.push(Vec::new()); }
    }
    runs
}

/// The words before the one being typed, and its letters so far.
fn context(line: &str) -> Option<(Vec<String>, &str)> {
    if line.starts_with(['/', '!']) || line.len() > TYPED { return None; }
    let start = line.rfind(char::is_whitespace).map_or(0, |at| at + line[at..].chars().next().map_or(1, char::len_utf8));
    let typed = line[start..].trim_start_matches(['"', '(']);
    if !typed.ends_with(|c: char| c.is_ascii_alphabetic()) || !is_word(typed) { return None; }
    Some((runs(&line[..start]).pop().unwrap_or_default(), typed))
}

static ON: AtomicBool = AtomicBool::new(false);
static LOADED: AtomicBool = AtomicBool::new(false);
static MODEL: Mutex<Option<Model>> = Mutex::new(None);

/// Switch predictions on or off. The first time, load the model in the
/// background and learn from the prompt history; until then nothing is shown.
pub fn enable(on: bool) {
    // Without colours the prediction would look like typed text.
    let on = on && std::env::var_os("NO_COLOR").is_none();
    ON.store(on, Ordering::Relaxed);
    if !on || LOADED.swap(true, Ordering::Relaxed) { return; }
    std::thread::spawn(|| {
        let Some(mut model) = Model::new() else { return };
        let history = std::fs::read_to_string(crate::config::history_read_path()).unwrap_or_default();
        // The editor's format: a version line, then prompts with escaped newlines.
        for prompt in history.lines().filter(|line| !line.starts_with('#')) { model.learn(&prompt.replace("\\n", "\n")); }
        *MODEL.lock() = Some(model);
    });
}

pub fn learn(prompt: &str) {
    if let Some(model) = MODEL.lock().as_mut() { model.learn(prompt); }
}

/// The rest of the word at the end of `line`.
pub fn complete(line: &str) -> Option<String> {
    if !ON.load(Ordering::Relaxed) { return None; }
    MODEL.lock().as_ref()?.complete(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_from_context_and_from_own_prompts() {
        let mut model = Model::new().expect("the word model loads");
        let full = |model: &Model, line: &str| model.complete(line).map(|rest| format!("{line}{rest}"));
        assert_eq!(full(&model, "can you pl").as_deref(), Some("can you please"));
        assert_eq!(full(&model, "Write a python fun").as_deref(), Some("Write a python function"));
        assert_eq!(full(&model, "THANK YOU VERY MU").as_deref(), Some("THANK YOU VERY MUCH"));
        assert_eq!(model.complete("run the hashc"), None);
        model.learn("run the hashcat benchmark");
        assert_eq!(model.complete("run the hashc"), None, "once may be a mistake");
        model.learn("run the hashcat benchmark");
        assert_eq!(full(&model, "please run the hashc").as_deref(), Some("please run the hashcat"));
        assert_eq!(full(&model, "run the ha").as_deref(), Some("run the hashcat"));
    }

    #[test]
    fn stays_quiet_in_paths_commands_and_finished_words() {
        let model = Model::new().unwrap();
        for line in ["", " ", "can you ", "/hel", "!pytho", "cat src/mai", "main.pytho", "foo_functio", "--pleas", "x1pleas", "příkla", "please", "don'"] {
            assert_eq!(model.complete(line), None, "{line:?}");
        }
        model.complete("日本語 pyth").expect("other text before the word is fine");
    }

    #[test]
    fn context_ends_at_sentences_and_code() {
        let words = |line| context(line).unwrap().0.join(" ");
        assert_eq!(words("Hello there, my \"good fri"), "hello there my good");
        assert_eq!(words("It works. Now le"), "now");
        assert_eq!(words("open src/main.rs and rea"), "and");
        assert_eq!(runs("Fix it, don’t wait. a1 ok"), [vec!["fix", "it", "don't", "wait"], vec![], vec!["ok"]]);
    }

    /// `PREDICT_EVAL=prompts.txt cargo test --release -p mycli predict_quality -- --ignored --nocapture`
    /// types every prompt letter by letter and learns from it afterwards.
    #[test]
    #[ignore]
    fn predict_quality() {
        let text = std::fs::read_to_string(std::env::var("PREDICT_EVAL").unwrap()).unwrap();
        let began = std::time::Instant::now();
        let mut model = Model::new().unwrap();
        println!("loaded in {:?}", began.elapsed());
        let (mut keys, mut saved, mut words, mut wrong, mut right) = (0usize, 0usize, 0, 0, 0);
        let mut times = Vec::new();
        for prompt in text.lines().filter(|line| !line.starts_with('/') && line.len() < TYPED) {
            keys += prompt.chars().count();
            let mut start = 0;
            for word in prompt.split_inclusive(' ') {
                let bare = word.trim_end();
                words += 1;
                let mut missed = false;
                for end in bare.char_indices().map(|(at, c)| at + c.len_utf8()).filter(|end| *end < bare.len()) {
                    let began = std::time::Instant::now();
                    let shown = model.complete(&prompt[..start + end]);
                    times.push(began.elapsed());
                    let Some(rest) = shown else { continue };
                    if bare[end..] == rest { saved += rest.len() + 1 - 1; right += 1; break; }
                    missed = true;
                }
                if missed { wrong += 1; }
                start += word.len();
            }
            model.learn(prompt);
        }
        times.sort();
        println!("{words} words: {:.1} % of keys saved, {:.0} right and {:.0} wrong per 100 words, {:?} typical, {:?} slowest 1 %",
            100.0 * saved as f64 / keys as f64, 100.0 * right as f64 / words as f64, 100.0 * wrong as f64 / words as f64,
            times[times.len() / 2], times[times.len() * 99 / 100]);
    }
}

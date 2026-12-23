//! Making candidate usernames: every combination, real words, or a typed list. Same order and rules as
//! the Python version. Generators call `f(name)` for each name; `f` returns false to stop early.

use rand::seq::{IndexedRandom, SliceRandom};
use rand::Rng;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

pub const MAX_WORDS: usize = 8;

/// What to generate (built from the Search settings by scan::build_plan).
#[derive(Clone, Default)]
pub struct Plan {
    pub lo: usize,
    pub hi: usize,
    pub tot_lo: usize,
    pub tot_hi: usize,
    pub limit: u64,
    pub chars: Vec<u8>,
    pub words: Option<Vec<String>>,
    pub wmin: usize,
    pub wmax: usize,
    pub must: String,
    pub place: String,
    pub sequential: bool,
    pub prefix: String,
    pub suffix: String,
    pub exclude: Vec<String>,
    pub built: Option<(usize, usize)>,  // word builder: (base words, names made)
    pub dmin: f64,
    pub dmax: f64,
    pub delay: f64,
    pub break_every: u64,
    pub break_secs: f64,
    pub time_limit: f64,
    pub stop_after: u64,
    pub skip_known: bool,
    pub results_file: PathBuf,
    pub rating: Option<(u32, u32)>,
}

// ------------------------------------------------------------------ cleaning text

fn fold_char(c: char) -> Option<&'static str> {
    Some(match c {
        'ß' => "ss", 'æ' => "ae", 'œ' => "oe", 'ø' => "o", 'đ' => "d", 'ł' => "l", 'ı' => "i", 'þ' => "th", 'ð' => "d",
        _ => return None,
    })
}

/// Lower-case, strip accents; None if it can't appear in a Discord username.
pub fn fold_text(text: &str) -> Option<String> {
    let mut w = String::new();
    for c in text.to_lowercase().chars() {
        match fold_char(c) {
            Some(s) => w.push_str(s),
            None => w.push(c),
        }
    }
    let w: String = w.nfkd().filter(|c| !is_combining_mark(*c)).collect();
    if w.is_empty() || w.contains("..") || !w.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.') {
        return None;
    }
    Some(w)
}

pub fn fold_word(word: &str) -> Option<String> {
    fold_text(word).filter(|w| (2..=32).contains(&w.len()))
}

/// A Hunspell .dic (or a plain one-word-per-line file) -> unique usable words.
pub fn parse_wordlist(text: &str, skip_caps: bool) -> Vec<String> {
    let (mut seen, mut out) = (HashSet::new(), vec![]);
    for (n, line) in text.lines().enumerate() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') || line.starts_with('\t') {
            continue;
        }
        if n == 0 && line.chars().all(|c| c.is_ascii_digit()) {
            continue;                                   // Hunspell header: number of entries
        }
        let mut word = line.split_whitespace().next().unwrap_or("");
        let b = word.as_bytes();
        let cut = (1..b.len()).find(|&i| b[i] == b'/' && b[i - 1] != b'\\');   // "word/FLAGS" - drop the flags
        if let Some(c) = cut {
            word = &word[..c];
        }
        if skip_caps && word.chars().next().is_some_and(char::is_uppercase) {
            continue;                                   // proper nouns
        }
        if word.chars().count() > 1 && word.chars().any(char::is_uppercase) && !word.chars().any(char::is_lowercase) {
            continue;                                   // abbreviations such as USA
        }
        if let Some(w) = fold_word(word) {
            if seen.insert(w.clone()) {
                out.push(w);
            }
        }
    }
    out
}

/// Names typed or pasted by the user -> (valid unique names, how many entries were not valid).
pub fn parse_name_list(text: &str) -> (Vec<String>, usize) {
    let (mut seen, mut out, mut bad) = (HashSet::new(), vec![], 0);
    for part in text.split(|c: char| c.is_whitespace() || c == ',' || c == ';').filter(|p| !p.is_empty()) {
        match fold_word(part) {
            None => bad += 1,
            Some(w) => {
                if seen.insert(w.clone()) {
                    out.push(w);
                }
            }
        }
    }
    (out, bad)
}

// ------------------------------------------------------------------ rating (same as shown on the page)

/// Out of 10: length (up to 4), digits (2), dots/underscores (2), easy to say (1), flows well (1).
pub fn name_rating(name: &str) -> u32 {
    let n = name.len();
    let mut score = match n { 0..=3 => 4, 4..=5 => 3, 6..=7 => 2, 8..=9 => 1, _ => 0 };
    let digits = name.bytes().filter(u8::is_ascii_digit).count();
    score += match digits { 0 => 2, 1 => 1, _ => 0 };
    let marks = name.bytes().filter(|b| *b == b'.' || *b == b'_').count();
    score += match marks { 0 => 2, 1 => 1, _ => 0 };
    let (mut longest, mut run, mut last) = (0, 0, None);
    for b in name.bytes() {
        let kind = b.is_ascii_lowercase().then(|| b"aeiouy".contains(&b));
        run = if kind.is_some() && kind == last { run + 1 } else if kind.is_some() { 1 } else { 0 };
        last = kind;
        longest = longest.max(run);
    }
    let vowel = name.bytes().any(|b| b"aeiouy".contains(&b));
    score + (vowel && longest < 5) as u32 + (vowel && longest < 3) as u32
}

pub fn out_of_range(name: &str, rng: Option<(u32, u32)>) -> bool {
    rng.is_some_and(|(lo, hi)| !(lo..=hi).contains(&name_rating(name)))
}

pub fn range_text((lo, hi): (u32, u32)) -> String {
    if lo == hi { format!("{lo}/10") } else { format!("{lo}-{hi}/10") }
}

// ------------------------------------------------------------------ counting

type Groups = BTreeMap<usize, Vec<String>>;

fn group(words: &[String]) -> Groups {
    let mut g = Groups::new();
    for w in words {
        g.entry(w.len()).or_default().push(w.clone());
    }
    g
}

/// How many ordered n-word sequences have `total` characters, given a length histogram.
fn ways(h: &BTreeMap<usize, f64>, n: usize, total: usize, memo: &mut HashMap<(usize, usize), f64>) -> f64 {
    if n == 0 {
        return if total == 0 { 1.0 } else { 0.0 };
    }
    if let Some(v) = memo.get(&(n, total)) {
        return *v;
    }
    let v = if n == 1 {
        h.get(&total).copied().unwrap_or(0.0)
    } else {
        h.iter().filter(|(l, _)| **l < total).map(|(l, c)| c * ways(h, n - 1, total - l, memo)).sum()
    };
    memo.insert((n, total), v);
    v
}

/// Number of names the plan can produce (an upper bound where duplicates are possible). Can be huge.
pub fn count_names(p: &Plan) -> f64 {
    let (lf, mut total) = (p.must.len(), 0.0);
    if let Some(words) = &p.words {
        let h: BTreeMap<usize, f64> = group(words).iter().map(|(l, v)| (*l, v.len() as f64)).collect();
        let mut memo = HashMap::new();
        for k in p.wmin..=p.wmax {
            for l in p.lo..=p.hi {
                if lf == 0 {
                    total += ways(&h, k, l, &mut memo);
                } else if l >= lf {
                    let m = k - 1;
                    let pos = if p.place == "any" && m > 0 { m + 1 } else { 1 };
                    total += pos as f64 * ways(&h, m, l - lf, &mut memo);
                }
            }
        }
    } else if lf > 0 {
        let c = p.chars.len() as f64;
        for l in p.lo.max(lf)..=p.hi {
            let rest = l - lf;
            total += (if p.place == "any" { rest + 1 } else { 1 }) as f64 * c.powi(rest as i32);
        }
    } else {
        total = (p.lo..=p.hi).map(|n| (p.chars.len() as f64).powi(n as i32)).sum();
    }
    if p.limit > 0 { total.min(p.limit as f64) } else { total }
}

// ------------------------------------------------------------------ generating

type Emit<'a> = &'a mut dyn FnMut(&str) -> bool;

/// Every concatenation of n pool words with exactly `total` characters, appended to `acc`.
fn combos(by: &Groups, n: usize, total: usize, acc: &mut String, f: Emit) -> bool {
    if n == 0 {
        return total != 0 || f(acc);
    }
    let (Some(&minl), Some(&maxl)) = (by.keys().next(), by.keys().next_back()) else { return true };
    if n == 1 {
        for w in by.get(&total).into_iter().flatten() {
            let len = acc.len();
            acc.push_str(w);
            let go = f(acc);
            acc.truncate(len);
            if !go {
                return false;
            }
        }
        return true;
    }
    for (&l, ws) in by {
        if total < l || total - l < (n - 1) * minl {
            break;
        }
        if total - l > (n - 1) * maxl {
            continue;
        }
        for w in ws {
            let len = acc.len();
            acc.push_str(w);
            let go = combos(by, n - 1, total - l, acc, f);
            acc.truncate(len);
            if !go {
                return false;
            }
        }
    }
    true
}

fn dict_names(p: &Plan, words: &[String], f: Emit) -> bool {
    let by = group(words);
    let (must, lf) = (p.must.as_str(), p.must.len());
    for l in p.lo..=p.hi {
        for k in p.wmin..=p.wmax {
            if lf == 0 {
                if !combos(&by, k, l, &mut String::new(), f) {
                    return false;
                }
                continue;
            }
            if l < lf {
                continue;
            }
            let (m, rest) = (k - 1, l - lf);
            let go = if m == 0 {
                rest != 0 || f(must)
            } else if p.place == "start" {
                combos(&by, m, rest, &mut must.to_string(), f)
            } else if p.place == "end" {
                combos(&by, m, rest, &mut String::new(), &mut |t: &str| f(&format!("{t}{must}")))
            } else {
                (0..=m).all(|pos| (0..=rest).all(|lt| {
                    combos(&by, pos, lt, &mut String::new(), &mut |left: &str| {
                        combos(&by, m - pos, rest - lt, &mut format!("{left}{must}"), f)
                    })
                }))
            };
            if !go {
                return false;
            }
        }
    }
    true
}

/// Every string of `len` characters from `chars`, in order (an odometer).
fn product(chars: &[u8], len: usize, f: Emit) -> bool {
    if chars.is_empty() {
        return len != 0 || f("");
    }
    let mut idx = vec![0usize; len];
    let mut buf: Vec<u8> = vec![chars[0]; len];
    loop {
        if !f(std::str::from_utf8(&buf).unwrap_or("")) {
            return false;
        }
        let mut i = len;
        loop {
            if i == 0 {
                return true;
            }
            i -= 1;
            idx[i] += 1;
            if idx[i] < chars.len() {
                buf[i] = chars[idx[i]];
                break;
            }
            idx[i] = 0;
            buf[i] = chars[0];
        }
    }
}

/// Discord rejects ".." anywhere, and a name that starts or ends with a period.
fn bad_shape(name: &str) -> bool {
    name.contains("..") || name.starts_with('.') || name.ends_with('.')
}

fn char_names(p: &Plan, f: Emit) -> bool {
    let (must, lf) = (p.must.as_str(), p.must.len());
    for l in p.lo.max(lf)..=p.hi {
        let rest = l - lf;
        let splits: Vec<usize> = match p.place.as_str() { "start" => vec![0], "end" => vec![rest], _ => (0..=rest).collect() };
        let go = product(&p.chars, rest, &mut |fill: &str| {
            splits.iter().all(|&sp| {
                let name = format!("{}{must}{}", &fill[..sp], &fill[sp..]);
                if bad_shape(&name) || (p.place == "any" && name.find(must) != Some(sp)) {
                    return true;    // same name already produced with the word at its first position
                }
                f(&name)
            })
        });
        if !go {
            return false;
        }
    }
    true
}

fn sequential_names(p: &Plan, f: Emit) -> bool {
    if let Some(words) = &p.words {
        return dict_names(p, words, f);
    }
    if !p.must.is_empty() {
        return char_names(p, f);
    }
    (p.lo..=p.hi).all(|len| product(&p.chars, len, &mut |name: &str| bad_shape(name) || f(name)))
}

fn random_candidate(p: &Plan, rng: &mut impl Rng) -> Option<String> {
    let (lf, must) = (p.must.len(), &p.must);
    let pick = |rng: &mut _, k: usize| -> String { (0..k).map(|_| *p.chars.choose(rng).unwrap_or(&b'a') as char).collect() };
    let name = if let Some(words) = &p.words {
        let k = rng.random_range(p.wmin..=p.wmax);
        let m = if lf > 0 { k - 1 } else { k };
        let mut parts: Vec<&str> = (0..m).filter_map(|_| words.choose(rng).map(String::as_str)).collect();
        if lf > 0 {
            let at = match p.place.as_str() { "start" => 0, "end" => m, _ => rng.random_range(0..=m) };
            parts.insert(at.min(parts.len()), must);
        }
        parts.concat()
    } else if lf > 0 {
        let lmin = p.lo.max(lf);
        if lmin > p.hi {
            return None;
        }
        let rest = rng.random_range(lmin..=p.hi) - lf;
        let fill = pick(rng, rest);
        let sp = match p.place.as_str() { "start" => 0, "end" => rest, _ => rng.random_range(0..=rest) };
        let name = format!("{}{must}{}", &fill[..sp], &fill[sp..]);
        if p.place == "any" && name.find(must.as_str()) != Some(sp) {
            return None;
        }
        name
    } else {
        let len = rng.random_range(p.lo..=p.hi);
        pick(rng, len)
    };
    (!bad_shape(&name) && (p.lo..=p.hi).contains(&name.len())).then_some(name)
}

fn random_names(p: &Plan, f: Emit) -> bool {
    let (mut seen, mut misses, mut rng) = (HashSet::new(), 0, rand::rng());
    while misses < 200_000 {                // stop once (nearly) everything has been produced
        match random_candidate(p, &mut rng) {
            Some(name) if !seen.contains(&name) => {
                misses = 0;
                if !f(&name) {
                    return false;
                }
                seen.insert(name);
            }
            _ => misses += 1,
        }
    }
    true
}

/// Every candidate username for a plan, honouring the start/end text, skip list and limit.
pub fn for_each_name(p: &Plan, f: Emit) {
    let mut i = 0u64;
    let mut wrap = |n: &str| -> bool {
        let name = if p.prefix.is_empty() && p.suffix.is_empty() { n.to_string() } else { format!("{}{n}{}", p.prefix, p.suffix) };
        if bad_shape(&name) || p.exclude.iter().any(|x| name.contains(x.as_str())) {
            return true;
        }
        if p.limit > 0 && i >= p.limit {
            return false;
        }
        i += 1;
        f(&name)
    };
    if p.sequential { sequential_names(p, &mut wrap) } else { random_names(p, &mut wrap) };
}

/// A few example names for the current settings (never looks at more than `scan` candidates).
pub fn sample_names(p: &Plan, n: usize, scan: usize) -> Vec<String> {
    let mut q = p.clone();
    q.limit = 0;
    let ex = std::mem::take(&mut q.exclude);
    let (mut out, mut seen) = (vec![], 0);
    for_each_name(&q, &mut |name: &str| {
        if !ex.iter().any(|x| name.contains(x.as_str())) {
            out.push(name.to_string());
        }
        seen += 1;
        out.len() < n && seen <= scan
    });
    out
}

pub fn shuffle<T>(v: &mut [T]) {
    v.shuffle(&mut rand::rng());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(chars: &str, lo: usize, hi: usize) -> Plan {
        Plan { lo, hi, tot_lo: lo, tot_hi: hi, chars: chars.bytes().collect(), wmin: 1, wmax: 1, place: "any".into(),
               sequential: true, ..Default::default() }
    }

    fn all(p: &Plan) -> Vec<String> {
        let mut v = vec![];
        for_each_name(p, &mut |n: &str| { v.push(n.to_string()); true });
        v
    }

    #[test]
    fn folding_and_word_lists() {
        assert_eq!(fold_text("Ćafé").as_deref(), Some("cafe"));
        assert_eq!(fold_text("Straße").as_deref(), Some("strasse"));
        assert_eq!(fold_text("it's"), None);
        assert_eq!(fold_text("a..b"), None);
        let w = parse_wordlist("3\nhello/AB\nParis\nUSA\nnaïve\nhello\nx\n", true);
        assert_eq!(w, ["hello", "naive"]);
        assert_eq!(parse_name_list("Abc, x;  good_one abc"), (vec!["abc".to_string(), "good_one".into()], 1));
    }

    #[test]
    fn every_combination_in_order_and_counted() {
        let p = plan("ab.", 1, 2);
        let v = all(&p);
        assert_eq!(v, ["a", "b", "aa", "ab", "ba", "bb"]);   // no "..", and no leading/trailing "."
        assert_eq!(count_names(&p), 12.0);   // an upper bound, like Python
    }

    #[test]
    fn must_contain_places() {
        let mut p = plan("ab", 3, 3);
        p.must = "x".into();
        let v = all(&p);
        assert_eq!(v.len() as f64, count_names(&p));
        assert!(v.iter().all(|n| n.contains('x') && n.len() == 3));
        p.place = "start".into();
        assert!(all(&p).iter().all(|n| n.starts_with('x')));
    }

    #[test]
    fn dictionary_words_with_must_and_limit() {
        let mut p = plan("", 4, 6);
        p.words = Some(vec!["ab".into(), "cd".into(), "efg".into()]);
        p.wmin = 2;
        p.wmax = 2;
        let v = all(&p);
        assert_eq!(v.len() as f64, count_names(&p));
        assert!(v.contains(&"abcd".to_string()) && v.contains(&"efgefg".to_string()));
        p.must = "zz".into();
        let v = all(&p);
        assert!(v.contains(&"zzab".to_string()) && v.contains(&"abzz".to_string()));
        p.limit = 2;
        assert_eq!(all(&p).len(), 2);
    }

    #[test]
    fn random_mode_makes_each_name_once() {
        let mut p = plan("ab", 2, 2);
        p.sequential = false;
        let mut v = all(&p);
        v.sort();
        assert_eq!(v, ["aa", "ab", "ba", "bb"]);
    }

    #[test]
    fn ratings_match_python() {
        let python = [("abc", 10), ("x1_9", 4), ("strengths", 5), ("aeiouy", 6), ("bcdfg", 7), ("a.b_c", 7),
                      ("qwrtzpl9", 4), ("yy", 10), ("name.._x1", 4), ("ab12345678901", 4)];   // from dsv_web.name_rating
        for (name, want) in python {
            assert_eq!(name_rating(name), want, "{name}");
        }
    }
}

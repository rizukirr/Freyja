//! Search by the words a text contains, and the merging of two rankings.

use super::Hit;
use std::collections::HashMap;

/// The words keyword search matches in `text`: each run of letters and
/// digits, lowercased.
///
/// `"Error E1042: disk-full"` gives `error`, `e1042`, `disk` and `full`. A
/// [`crate::VectorStore`] of your own can split texts and queries with it, so
/// it matches the words [`crate::InMemoryVectors`] matches.
///
/// ```
/// assert_eq!(freyja::keywords("Error E1042: disk-full"), ["error", "e1042", "disk", "full"]);
/// ```
pub fn keywords(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// How much a repeated word adds, and how much a long text is discounted,
/// in BM25. These are the values most search engines start from.
const SATURATION: f32 = 1.2;
const LENGTH_WEIGHT: f32 = 0.75;

/// Which texts hold each word, and how often, for BM25 scoring.
#[derive(Debug, Default)]
pub(super) struct Postings {
    /// Each word, with the position of every text holding it and how many
    /// times it does, in the order the texts were added.
    words: HashMap<Box<str>, Vec<(u32, u32)>>,
    /// How many words each text has, by position.
    lengths: Vec<u32>,
    total: u64,
}

impl Postings {
    /// Adds the text at the next position.
    pub(super) fn add(&mut self, text: &str) {
        let at = u32::try_from(self.lengths.len()).unwrap_or(u32::MAX);
        let mut counts: HashMap<String, u32> = HashMap::new();
        let mut length = 0u32;
        for word in keywords(text) {
            *counts.entry(word).or_default() += 1;
            length += 1;
        }
        for (word, count) in counts {
            self.words
                .entry(word.into_boxed_str())
                .or_default()
                .push((at, count));
        }
        self.lengths.push(length);
        self.total += u64::from(length);
    }

    /// The BM25 score of every text holding a word of `query`, as
    /// `(score, position)`, in no order.
    pub(super) fn score(&self, query: &str) -> Vec<(f32, usize)> {
        let texts = self.lengths.len();
        if texts == 0 {
            return Vec::new();
        }
        let average = self.total as f32 / texts as f32;
        let mut query = keywords(query);
        query.sort_unstable();
        query.dedup();
        let mut scores: HashMap<u32, f32> = HashMap::new();
        for word in &query {
            let Some(postings) = self.words.get(word.as_str()) else {
                continue;
            };
            let holding = postings.len() as f32;
            // Rarer words weigh more. Never negative, so a word in most
            // texts still counts a little.
            let rarity = (1.0 + (texts as f32 - holding + 0.5) / (holding + 0.5)).ln();
            for &(at, count) in postings {
                let count = count as f32;
                let length = self.lengths[at as usize] as f32;
                let norm = 1.0 - LENGTH_WEIGHT + LENGTH_WEIGHT * length / average.max(1.0);
                *scores.entry(at).or_default() +=
                    rarity * count * (SATURATION + 1.0) / (count + SATURATION * norm);
            }
        }
        scores
            .into_iter()
            .map(|(at, score)| (score, at as usize))
            .collect()
    }
}

/// How far down a ranking a hit's weight falls off in reciprocal rank
/// fusion. 60 is the value its authors found works across collections.
const FUSION_DEPTH: f32 = 60.0;

/// Merges two rankings of the same texts by reciprocal rank fusion, and
/// keeps the `k` best.
///
/// A hit scores `1 / (60 + rank)` in each list it appears in, summed, so a
/// text high in both beats one high in only one. Scores from the two lists
/// are never compared, only positions, since a cosine similarity and a
/// keyword score are on different scales. The same text with the same
/// metadata in both lists is one hit. Equal scores keep the order of the
/// first list, then of the second.
pub(super) fn fuse(first: Vec<Hit>, second: Vec<Hit>, k: usize) -> Vec<Hit> {
    let mut fused: Vec<(f32, Hit)> = Vec::with_capacity(first.len() + second.len());
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    for list in [first, second] {
        for (rank, hit) in list.into_iter().enumerate() {
            let weight = 1.0 / (FUSION_DEPTH + rank as f32 + 1.0);
            let key = (hit.text.clone(), hit.metadata.to_string());
            match seen.get(&key) {
                Some(&at) => fused[at].0 += weight,
                None => {
                    seen.insert(key, fused.len());
                    fused.push((weight, hit));
                }
            }
        }
    }
    // Stable, so equal scores keep the order they were first seen in.
    fused.sort_by(|a, b| b.0.total_cmp(&a.0));
    fused.truncate(k);
    fused
        .into_iter()
        .map(|(score, mut hit)| {
            hit.score = score;
            hit
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_anything_but_letters_and_digits() {
        assert_eq!(
            keywords("Déjà vu, E1042!  x_y"),
            ["déjà", "vu", "e1042", "x", "y"]
        );
        assert!(keywords(" -- ").is_empty());
    }

    #[test]
    fn a_rare_word_outweighs_a_common_one() {
        let mut postings = Postings::default();
        for text in ["the cat", "the dog", "the bird", "the error e1042"] {
            postings.add(text);
        }
        let mut scored = postings.score("the e1042");
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        assert_eq!(scored[0].1, 3, "the text with the rare word first");
        assert_eq!(scored.len(), 4, "every text holding a word of the query");
        assert!(postings.score("nothing here").is_empty());
    }

    #[test]
    fn a_word_repeated_counts_more_in_a_short_text() {
        let mut postings = Postings::default();
        postings.add("refund refund policy");
        postings.add("refund and a very long text about many other things entirely");
        let scored: HashMap<usize, f32> = postings
            .score("refund")
            .into_iter()
            .map(|(score, at)| (at, score))
            .collect();
        assert!(scored[&0] > scored[&1]);
    }

    #[test]
    fn fusion_ranks_a_text_found_twice_first() {
        let hit = |text: &str| Hit::new(text, 0.0);
        let fused = fuse(
            vec![hit("a"), hit("b"), hit("c")],
            vec![hit("c"), hit("d")],
            3,
        );
        let texts: Vec<&str> = fused.iter().map(|hit| hit.text.as_str()).collect();
        assert_eq!(texts, ["c", "a", "b"]);
        assert!((fused[0].score - (1.0 / 63.0 + 1.0 / 61.0)).abs() < 1e-6);
    }

    #[test]
    fn fusion_keeps_texts_with_different_metadata_apart() {
        let first = vec![Hit::new("same", 0.0).metadata(serde_json::json!({"page": 1}))];
        let second = vec![Hit::new("same", 0.0).metadata(serde_json::json!({"page": 2}))];
        assert_eq!(fuse(first, second, 5).len(), 2);
    }
}

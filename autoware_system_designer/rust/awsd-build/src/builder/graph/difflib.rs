// Copyright 2026 TIER IV, inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Close matches of a name among candidates, as `difflib.get_close_matches` of the Python standard library
//! ranks them; the suggestions of an error message are part of its text.

use std::collections::{HashMap, HashSet};

/// Matcher of one second sequence against many first ones: `difflib.SequenceMatcher` without a junk function.
struct SequenceMatcher {
    b: Vec<char>,
    /// Positions of each element of `b`, without the popular ones.
    b2j: HashMap<char, Vec<usize>>,
}

impl SequenceMatcher {
    fn new(b: &str) -> SequenceMatcher {
        let b: Vec<char> = b.chars().collect();
        let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
        for (index, element) in b.iter().enumerate() {
            b2j.entry(*element).or_default().push(index);
        }
        // Purge popular elements that are not junk
        let n = b.len();
        if n >= 200 {
            let ntest = n / 100 + 1;
            let popular: HashSet<char> = b2j
                .iter()
                .filter(|(_, indices)| indices.len() > ntest)
                .map(|(element, _)| *element)
                .collect();
            for element in popular {
                b2j.remove(&element);
            }
        }
        SequenceMatcher { b, b2j }
    }

    /// Longest matching block in `a[alo..ahi]` and `b[blo..bhi]`: the earliest in `a`, then the earliest in `b`.
    fn find_longest_match(&self, a: &[char], alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
        let b = &self.b;
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0usize);
        // length of the longest match ending with a[i - 1] and b[j]
        let mut j2len: HashMap<usize, usize> = HashMap::new();
        for (i, element) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut newj2len: HashMap<usize, usize> = HashMap::new();
            if let Some(indices) = self.b2j.get(element) {
                for &j in indices {
                    // a[i] matches b[j]
                    if j < blo {
                        continue;
                    }
                    if j >= bhi {
                        break;
                    }
                    let previous = if j == 0 {
                        0
                    } else {
                        j2len.get(&(j - 1)).copied().unwrap_or(0)
                    };
                    let k = previous + 1;
                    newj2len.insert(j, k);
                    if k > bestsize {
                        besti = i + 1 - k;
                        bestj = j + 1 - k;
                        bestsize = k;
                    }
                }
            }
            j2len = newj2len;
        }

        // Extend the best by elements on each end; popular elements match here.
        while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] {
            besti -= 1;
            bestj -= 1;
            bestsize += 1;
        }
        while besti + bestsize < ahi && bestj + bestsize < bhi && a[besti + bestsize] == b[bestj + bestsize] {
            bestsize += 1;
        }
        (besti, bestj, bestsize)
    }

    /// `SequenceMatcher.ratio()` with `a` as the first sequence.
    fn ratio(&self, a: &[char]) -> f64 {
        let (la, lb) = (a.len(), self.b.len());
        let mut queue = vec![(0, la, 0, lb)];
        let mut matches = 0usize;
        while let Some((alo, ahi, blo, bhi)) = queue.pop() {
            let (i, j, k) = self.find_longest_match(a, alo, ahi, blo, bhi);
            if k > 0 {
                matches += k;
                if alo < i && blo < j {
                    queue.push((alo, i, blo, j));
                }
                if i + k < ahi && j + k < bhi {
                    queue.push((i + k, ahi, j + k, bhi));
                }
            }
        }
        let length = la + lb;
        if length > 0 {
            2.0 * matches as f64 / length as f64
        } else {
            1.0
        }
    }
}

/// The best "good enough" matches of `word` among `possibilities`: at most `n`, each scoring at least `cutoff`,
/// the most similar first.
pub fn get_close_matches<S: AsRef<str>>(word: &str, possibilities: &[S], n: usize, cutoff: f64) -> Vec<String> {
    let matcher = SequenceMatcher::new(word);
    let mut result: Vec<(f64, &str)> = Vec::new();
    for candidate in possibilities {
        let candidate = candidate.as_ref();
        let chars: Vec<char> = candidate.chars().collect();
        let ratio = matcher.ratio(&chars);
        if ratio >= cutoff {
            result.push((ratio, candidate));
        }
    }
    // The n largest of (score, text), the largest first.
    result.sort_by(|left, right| {
        right
            .0
            .partial_cmp(&left.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| right.1.cmp(left.1))
    });
    result.into_iter().take(n).map(|(_, text)| text.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_matches_are_ranked_as_difflib_ranks_them() {
        let pool = ["ape", "apple", "peach", "puppy"];
        assert_eq!(get_close_matches("appel", &pool, 3, 0.6), ["apple", "ape"]);
        let keywords = ["while", "wheel", "whale", "awhile", "with"];
        assert_eq!(
            get_close_matches("wheel", &keywords, 5, 0.6),
            ["wheel", "while", "whale"]
        );
        assert!(get_close_matches("accept", &pool, 5, 0.6).is_empty());
        assert_eq!(get_close_matches("", &[""], 5, 0.6), [""]);
    }

    /// Cases answered by `difflib.get_close_matches` of Python 3.12: word, pool, n, cutoff, matches.
    type Case = (
        &'static str,
        &'static [&'static str],
        usize,
        f64,
        &'static [&'static str],
    );
    const CASES: &[Case] = &[
        ("ane_path", &["pose", "pointcloud_raw", "image"], 5, 0.5, &[]),
        (
            "ntwist",
            &["pointcloud", "trajectory", "state", "pose", "camera_info", "output"],
            5,
            0.5,
            &[],
        ),
        (
            "trajectory",
            &[
                "pose_cov",
                "image_raw",
                "output",
                "trajectory",
                "cmd",
                "pose",
                "objects",
            ],
            3,
            0.6,
            &["trajectory"],
        ),
        (
            "objects",
            &[
                "path",
                "pose",
                "control_cmd",
                "object",
                "pointcloud_raw",
                "pose_cov",
                "map",
            ],
            5,
            0.5,
            &["object"],
        ),
        (
            "image",
            &[
                "cmd",
                "pointcloud",
                "pose_cov",
                "output",
                "map",
                "tracked_objects",
                "odometry",
            ],
            5,
            0.75,
            &[],
        ),
        (
            "camer_ino",
            &["trajectory", "object", "cmd", "state", "pointcloud"],
            5,
            0.6,
            &[],
        ),
        (
            "dws",
            &[
                "camera_info",
                "object",
                "lane_path",
                "objects",
                "odometry",
                "state",
                "output",
            ],
            5,
            0.5,
            &[],
        ),
        (
            "sta",
            &["pose_cov", "odom", "pointcloud", "cmd", "traj", "odometry"],
            5,
            0.75,
            &[],
        ),
        (
            "pointcloud",
            &[
                "cmd",
                "path",
                "vector_map",
                "pose_cov",
                "odom",
                "status",
                "image_raw",
                "image",
            ],
            1,
            0.6,
            &[],
        ),
        ("pmage", &["tracked_objects", "state", "path"], 1, 0.75, &[]),
        (
            "troajecty",
            &["objects", "camera_info", "pose", "traj", "cmd"],
            3,
            0.6,
            &["objects", "traj"],
        ),
        (
            "cohantrol_cmd",
            &["pose_cov", "object", "traj", "path", "input", "objects"],
            3,
            0.75,
            &[],
        ),
        (
            "imagev",
            &[
                "output",
                "odom",
                "control_cmd",
                "pose",
                "image_raw",
                "vector_map",
                "map",
                "pose_cov",
            ],
            1,
            0.6,
            &["image_raw"],
        ),
        ("veccttorf_map", &["pointcloud_raw", "input", "pose_cov"], 1, 0.75, &[]),
        ("cointcloumd_raw", &["vector_map", "traj", "image", "map"], 3, 0.6, &[]),
        (
            "pointcloud_raw",
            &[
                "odometry",
                "odom",
                "state",
                "cmd",
                "path",
                "pointcloud",
                "objects",
                "pointcloud_raw",
                "lane_path",
            ],
            5,
            0.6,
            &["pointcloud_raw", "pointcloud"],
        ),
        (
            "gdometry",
            &["image", "objects", "cmd", "pose", "input", "twist", "path"],
            5,
            0.5,
            &[],
        ),
        (
            "cf",
            &[
                "pose",
                "twist",
                "lane_path",
                "vector_map",
                "trajectory",
                "map",
                "tracked_objects",
            ],
            1,
            0.6,
            &[],
        ),
        (
            "statpus",
            &["status", "input", "traj", "odometry", "tracked_objects"],
            5,
            0.75,
            &["status"],
        ),
        (
            "idmglge",
            &["tracked_objects", "odometry", "map", "input", "vector_map"],
            3,
            0.75,
            &[],
        ),
        (
            "pointcloud",
            &[
                "cmd",
                "tracked_objects",
                "odometry",
                "object",
                "camera_info",
                "lane_path",
            ],
            1,
            0.75,
            &[],
        ),
        (
            "eiafe_raw",
            &[
                "odom",
                "vector_map",
                "objects",
                "map",
                "control_cmd",
                "odometry",
                "image",
            ],
            1,
            0.75,
            &[],
        ),
        (
            "zpose",
            &[
                "vector_map",
                "pointcloud_raw",
                "twist",
                "objects",
                "camera_info",
                "tracked_objects",
                "map",
                "input",
            ],
            3,
            0.5,
            &[],
        ),
        (
            "paih",
            &["camera_info", "objects", "output", "image", "odom", "pose_cov", "twist"],
            3,
            0.75,
            &[],
        ),
        (
            "objects",
            &[
                "object",
                "map",
                "input",
                "objects",
                "state",
                "control_cmd",
                "odometry",
                "pointcloud_raw",
                "output",
            ],
            3,
            0.75,
            &["objects", "object"],
        ),
        (
            "tqiwisbt",
            &["pose", "input", "pointcloud", "odom", "lane_path", "map"],
            5,
            0.75,
            &[],
        ),
        (
            "twost",
            &["pose", "odometry", "twist", "trajectory", "cmd", "traj", "state"],
            1,
            0.6,
            &["twist"],
        ),
        ("ojentos", &["tracked_objects", "control_cmd", "path"], 1, 0.5, &[]),
        (
            "ced",
            &[
                "pointcloud_raw",
                "image_raw",
                "odometry",
                "object",
                "trajectory",
                "control_cmd",
                "camera_info",
                "twist",
            ],
            3,
            0.6,
            &[],
        ),
        ("camer_info", &["status", "image", "input"], 3, 0.75, &[]),
    ];

    #[test]
    fn matches_agree_with_difflib() {
        for (word, pool, n, cutoff, expected) in CASES {
            assert_eq!(
                get_close_matches(word, pool, *n, *cutoff),
                *expected,
                "{word} in {pool:?}"
            );
        }
    }

    #[test]
    fn equal_scores_are_ordered_by_text_from_the_largest() {
        assert_eq!(get_close_matches("ab", &["abc", "abd", "xbz"], 5, 0.6), ["abd", "abc"]);
    }
}

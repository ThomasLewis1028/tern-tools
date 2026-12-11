//! A line diff, as the unified text Tern's `diff` element draws: what changed on disk against what is in the
//! editor.

/// The biggest middle part (after common first and last lines are skipped) that is compared line by line; past it
/// the whole middle shows as replaced.
const MAX_MIDDLE: usize = 1500;
/// Unchanged lines shown around a change.
const CONTEXT: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
	Keep,
	Del,
	Add,
}

/// A unified diff of `old` to `new` (hunks only, no file header); empty when the texts are the same.
pub fn unified(old: &str, new: &str) -> String {
	let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
	let ops = script(&a, &b);
	hunks(&ops, &a, &b)
}

/// Lines added and removed.
pub fn counts(old: &str, new: &str) -> (usize, usize) {
	let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
	let ops = script(&a, &b);
	(ops.iter().filter(|o| **o == Op::Add).count(), ops.iter().filter(|o| **o == Op::Del).count())
}

fn script(a: &[&str], b: &[&str]) -> Vec<Op> {
	let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
	let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
	let (ma, mb) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
	let mut ops = vec![Op::Keep; prefix];
	if ma.len() > MAX_MIDDLE || mb.len() > MAX_MIDDLE {
		ops.extend(std::iter::repeat_n(Op::Del, ma.len()));
		ops.extend(std::iter::repeat_n(Op::Add, mb.len()));
	} else {
		ops.extend(lcs(ma, mb));
	}
	ops.extend(std::iter::repeat_n(Op::Keep, suffix));
	ops
}

/// The edit script by the longest common subsequence.
fn lcs(a: &[&str], b: &[&str]) -> Vec<Op> {
	let (n, m) = (a.len(), b.len());
	// len[i][j]: the common subsequence of a[i..] and b[j..].
	let mut len = vec![0u32; (n + 1) * (m + 1)];
	let at = |i: usize, j: usize| i * (m + 1) + j;
	for i in (0..n).rev() {
		for j in (0..m).rev() {
			len[at(i, j)] =
				if a[i] == b[j] { len[at(i + 1, j + 1)] + 1 } else { len[at(i + 1, j)].max(len[at(i, j + 1)]) };
		}
	}
	let (mut i, mut j, mut out) = (0, 0, Vec::new());
	while i < n && j < m {
		if a[i] == b[j] {
			out.push(Op::Keep);
			i += 1;
			j += 1;
		} else if len[at(i + 1, j)] >= len[at(i, j + 1)] {
			out.push(Op::Del);
			i += 1;
		} else {
			out.push(Op::Add);
			j += 1;
		}
	}
	out.extend(std::iter::repeat_n(Op::Del, n - i));
	out.extend(std::iter::repeat_n(Op::Add, m - j));
	out
}

fn hunks(ops: &[Op], a: &[&str], b: &[&str]) -> String {
	// Positions in the script that change something, grouped when their context would touch.
	let changed: Vec<usize> = ops.iter().enumerate().filter(|(_, o)| **o != Op::Keep).map(|(i, _)| i).collect();
	let mut out = String::new();
	let mut k = 0;
	while k < changed.len() {
		let start = changed[k].saturating_sub(CONTEXT);
		let mut last = changed[k];
		while k + 1 < changed.len() && changed[k + 1] <= last + 2 * CONTEXT + 1 {
			k += 1;
			last = changed[k];
		}
		k += 1;
		let end = (last + CONTEXT + 1).min(ops.len());
		// Line numbers at the hunk's start.
		let old_start = ops[..start].iter().filter(|o| **o != Op::Add).count();
		let new_start = ops[..start].iter().filter(|o| **o != Op::Del).count();
		let (mut oi, mut ni) = (old_start, new_start);
		let mut body = String::new();
		let (mut old_n, mut new_n) = (0, 0);
		for op in &ops[start..end] {
			match op {
				Op::Keep => {
					body.push_str(&format!(" {}\n", a[oi]));
					oi += 1;
					ni += 1;
					old_n += 1;
					new_n += 1;
				}
				Op::Del => {
					body.push_str(&format!("-{}\n", a[oi]));
					oi += 1;
					old_n += 1;
				}
				Op::Add => {
					body.push_str(&format!("+{}\n", b[ni]));
					ni += 1;
					new_n += 1;
				}
			}
		}
		out.push_str(&format!("@@ -{},{} +{},{} @@\n{body}", old_start + 1, old_n, new_start + 1, new_n));
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_same_text_has_no_diff() {
		assert_eq!(unified("a\nb\n", "a\nb\n"), "");
		assert_eq!(counts("a\nb", "a\nb"), (0, 0));
	}

	#[test]
	fn a_change_is_a_hunk_with_context() {
		let d = unified("one\ntwo\nthree\nfour\nfive\nsix\nseven\n", "one\ntwo\nthree\nFOUR\nfive\nsix\nseven\n");
		assert_eq!(d, "@@ -2,5 +2,5 @@\n two\n three\n-four\n+FOUR\n five\n six\n");
		assert_eq!(counts("a\nb\nc", "a\nB\nc\nd"), (2, 1));
	}

	#[test]
	fn far_apart_changes_are_two_hunks_and_additions_and_removals_work() {
		let old: String = (1..=20).map(|i| format!("l{i}\n")).collect();
		let new = old.replace("l2\n", "").replace("l19\n", "l19\nl19b\n");
		let d = unified(&old, &new);
		assert_eq!(d.matches("@@").count() / 2, 2, "{d}");
		assert!(d.contains("-l2\n") && d.contains("+l19b\n"), "{d}");
	}

	#[test]
	fn a_huge_rewrite_is_still_answered() {
		let old: String = (0..3000).map(|i| format!("a{i}\n")).collect();
		let new: String = (0..3000).map(|i| format!("b{i}\n")).collect();
		assert_eq!(counts(&old, &new), (3000, 3000));
	}
}

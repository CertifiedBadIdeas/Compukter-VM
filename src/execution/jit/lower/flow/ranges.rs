/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Signed interval facts. Arithmetic that could wrap loses its bounds.
//! Only a singleton computed with exact Guest semantics may replace a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range(i32, i32);
impl Range {
    pub const ANY: Self = Self(i32::MIN, i32::MAX);
    pub const NON_NEGATIVE: Self = Self(0, i32::MAX);
    pub fn exact(x: i32) -> Self {
        Self(x, x)
    }
    pub fn constant(self) -> Option<i32> {
        (self.0 == self.1).then_some(self.0)
    }
    pub fn union(self, other: Self) -> Self {
        Self(self.0.min(other.0), self.1.max(other.1))
    }

    pub fn disjoint(self, other: Self) -> bool {
        self.1 < other.0 || other.1 < self.0
    }

    pub fn nonnegative_max(self) -> Option<i32> {
        (self.0 >= 0).then_some(self.1)
    }

    pub fn boolean(self) -> bool {
        self.0 >= 0 && self.1 <= 1
    }

    pub fn binary(self, code: u32, b: Self) -> Self {
        let Self(l, h) = self;
        let Self(x, y) = b;
        let interval = |lo: Option<i32>, hi: Option<i32>| match (lo, hi) {
            (Some(lo), Some(hi)) => Self(lo, hi),
            _ => Self::ANY,
        };
        match code {
            1 => return interval(l.checked_add(x), h.checked_add(y)),
            5 => return interval(l.checked_sub(y), h.checked_sub(x)),
            9 | 121 | 125 | 129 if l == h && x == y => {
                return Self::exact(match code {
                    9 => l.wrapping_mul(x),
                    121 => l & x,
                    125 => l | x,
                    _ => l ^ x,
                })
            }
            121 if x == y && x >= 0 => return Self(0, x),
            9 | 121 | 125 | 129 => return Self::ANY,
            _ => {}
        }
        let (yes, no) = match code {
            29 | 53 => (l == h && x == y && l == x, h < x || y < l),
            33 | 57 => (h < x || y < l, l == h && x == y && l == x),
            61 | 65 | 69 | 73 if l < 0 || x < 0 => (false, false),
            37 | 61 => (h < x, l >= y),
            41 | 65 => (h <= x, l > y),
            45 | 69 => (l > y, h <= x),
            49 | 73 => (l >= y, h < x),
            _ => return Self::ANY,
        };
        Self(i32::from(yes), i32::from(!no))
    }

    pub fn refine(self, code: u32, b: Self, yes: bool) -> (Self, Self) {
        // Normalize to a < b or a <= b. Never reinterpret negative bounds
        // as unsigned. Saturation is conservative on an impossible edge.
        let (swap, strict) = match code {
            37 => (!yes, yes),
            41 => (!yes, !yes),
            45 => (yes, yes),
            49 => (yes, !yes),
            _ => return (self, b),
        };
        let (mut l, mut r) = if swap { (b, self) } else { (self, b) };
        l.1 = l.1.min(r.1.saturating_sub(i32::from(strict)));
        r.0 = r.0.max(l.0.saturating_add(i32::from(strict)));
        if swap {
            (r, l)
        } else {
            (l, r)
        }
    }
}

#[test]
fn signed_edges_and_unsigned_comparisons_cover_all_endpoint_pairs() {
    let points = [i32::MIN, -100, -1, 0, 1, 100, i32::MAX];
    let intervals: Vec<_> = points
        .into_iter()
        .flat_map(|x| {
            points
                .into_iter()
                .filter(move |&y| y >= x)
                .map(move |y| Range(x, y))
        })
        .collect();
    for &a in &intervals {
        for &b in &intervals {
            for x in [a.0, a.1] {
                for y in [b.0, b.1] {
                    for (code, actual) in [
                        (37, x < y),
                        (41, x <= y),
                        (45, x > y),
                        (49, x >= y),
                        (61, (x as u32) < y as u32),
                        (69, (x as u32) > y as u32),
                    ] {
                        if let Some(bit) = a.binary(code, b).constant() {
                            assert_eq!(bit, i32::from(actual));
                        }
                        let (l, r) = a.refine(code, b, actual);
                        assert!((l.0..=l.1).contains(&x) && (r.0..=r.1).contains(&y));
                    }
                }
            }
        }
    }
}

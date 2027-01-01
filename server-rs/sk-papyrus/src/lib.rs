//! The server-side Papyrus runtime (docs/design/world-model.md): runs Skyrim's original compiled quest
//! scripts without the game. A port of the C++ runtime in papyrus/ (which stays the reference): the
//! port is checked against it fragment by fragment (`shieldkin-papyrus --coverage --trace` on both,
//! byte-identical traces), so behaviour, iteration orders and even float rounding follow it exactly.
//!
//! Strings: Papyrus text is bytes (cp1252 in the .pex files, UTF-8 bytes in the bindings), and the C++
//! runtime treats it as raw bytes. Here every byte is one `char` (latin1), so comparisons, ordering,
//! lower-casing and the bytes written out all match the C++ side.

pub mod model;
pub mod host;
mod natives;
pub use natives::length_of;
pub mod pex;
pub mod runtime;
pub mod scenes;
pub mod vm;
pub mod worldcache;

#[cfg(test)]
mod tests;

/// Bytes -> a string with one char per byte (latin1).
pub fn from_bytes(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

/// The bytes a latin1 string stands for.
pub fn to_bytes(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

/// ASCII lower case, like the C++ `Lower` (`std::tolower` in the C locale: other bytes unchanged).
pub fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

/// `printf("%08X", v)`.
pub fn hex(v: u32) -> String {
    format!("{v:08X}")
}

/// The C library's `strtol(s, nullptr, 10)` truncated to 32 bits, as `Value::AsInt` does for strings:
/// leading space, a sign, as many digits as there are; out-of-range values clamp to the 64-bit limits.
pub fn strtol_i32(s: &str) -> i32 {
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() && matches!(b[i], ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r') {
        i += 1;
    }
    let neg = i < b.len() && b[i] == '-';
    if i < b.len() && (b[i] == '-' || b[i] == '+') {
        i += 1;
    }
    let mut v: i128 = 0;
    let mut any = false;
    while i < b.len() && b[i].is_ascii_digit() {
        v = (v * 10 + (b[i] as i128 - '0' as i128)).min(i64::MAX as i128 + 1);
        any = true;
        i += 1;
    }
    if !any {
        return 0;
    }
    let v = if neg { (-v).max(i64::MIN as i128) } else { v.min(i64::MAX as i128) };
    v as i64 as i32
}

/// The C library's `strtof(s, nullptr)` for what Papyrus strings hold: leading space, then a decimal
/// number (or inf/infinity/nan); the longest valid prefix, 0 if none. Correctly rounded, like libc.
/// (r684) On the string's bytes, allocating nothing: every character it accepts is ASCII, so a byte walk stops where the old
/// character walk stopped, and the text it hands the standard parser is the same slice (bit-identical to that walk: tests.rs keeps
/// it as the reference). The world.txt load calls it ~10 million times; the walk's three allocations a call were 36 % of
/// `Model::load_world`. The only path since r721 (it was SK_FAST_START's, proven in the gym on build 427).
pub fn strtof(s: &str) -> f32 {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r') {
        i += 1;
    }
    let start = i;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    let neg = start < b.len() && b[start] == b'-';
    let word = |w: &[u8]| b.len() >= i + w.len() && b[i..i + w.len()].eq_ignore_ascii_case(w);
    if word(b"inf") {
        return if neg { f32::NEG_INFINITY } else { f32::INFINITY };
    }
    if word(b"nan") {
        return f32::NAN;
    }
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return 0.0;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'-' || b[j] == b'+') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    // (start and i sit on ASCII bytes, so the slice is on character boundaries)
    s[start..i].parse::<f32>().unwrap_or(0.0)
}

/// `std::mt19937` with the distributions as libc++ implements them, so `Utility.RandomInt` and
/// `Utility.RandomFloat` draw the same numbers as the C++ runtime (both seed 7).
#[derive(Clone)]
pub struct Mt19937 {
    mt: [u32; 624],
    idx: usize,
}

impl Mt19937 {
    pub fn new(seed: u32) -> Self {
        let mut mt = [0u32; 624];
        mt[0] = seed;
        for i in 1..624 {
            mt[i] = 1812433253u32.wrapping_mul(mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_add(i as u32);
        }
        Mt19937 { mt, idx: 624 }
    }

    pub fn next_u32(&mut self) -> u32 {
        if self.idx >= 624 {
            for i in 0..624 {
                let y = (self.mt[i] & 0x8000_0000) | (self.mt[(i + 1) % 624] & 0x7FFF_FFFF);
                let mut v = self.mt[(i + 397) % 624] ^ (y >> 1);
                if y & 1 != 0 {
                    v ^= 0x9908_B0DF;
                }
                self.mt[i] = v;
            }
            self.idx = 0;
        }
        let mut y = self.mt[self.idx];
        self.idx += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9D2C_5680;
        y ^= (y << 15) & 0xEFC6_0000;
        y ^ (y >> 18)
    }

    /// libc++ `uniform_int_distribution<int32_t>(lo, hi)`: take the needed low bits, reject out of range.
    pub fn uniform_int(&mut self, lo: i32, hi: i32) -> i32 {
        let rp = (hi as u32).wrapping_sub(lo as u32).wrapping_add(1);
        if rp == 1 {
            return lo;
        }
        if rp == 0 {
            return self.next_u32() as i32;
        }
        let mut w = 32 - rp.leading_zeros() as usize - 1;
        if rp & (u32::MAX >> (32 - w)) != 0 {
            w += 1;
        }
        let mask = u32::MAX >> (32 - w);
        loop {
            let u = self.next_u32() & mask;
            if u < rp {
                return (u.wrapping_add(lo as u32)) as i32;
            }
        }
    }

    /// libc++ `uniform_real_distribution<float>(lo, hi)`: generate_canonical<float, 24> from one draw,
    /// then `(hi - lo) * c + lo` (fused into one multiply-add by the arm64 build).
    pub fn uniform_float(&mut self, lo: f32, hi: f32) -> f32 {
        let c = (self.next_u32() as f32) * (1.0 / 4294967296.0f32);
        (hi - lo).mul_add(c, lo)
    }
}

/// `std::sort` as libc++ (LLVM 17, the Xcode 16 SDK) implements it for a custom comparator, so ties in the
/// reports come out in the same order as the C++ tool's: introsort with median-of-three / ninther pivots,
/// partitions with equals on the right (left after an equal pivot), insertion sort below 24 elements.
/// The pivot stays in its slot while partitioning and is swapped into place at the end, which leaves the
/// same arrangement as libc++ moving it out and back.
pub fn sort<T>(v: &mut [T], less: impl Fn(&T, &T) -> bool) {
    let depth = if v.len() > 1 { 2 * (usize::BITS - 1 - v.len().leading_zeros()) as usize } else { 0 };
    introsort(v, 0, v.len(), &less, depth, true);
}

fn sort3<T>(v: &mut [T], x: usize, y: usize, z: usize, less: &dyn Fn(&T, &T) -> bool) {
    if !less(&v[y], &v[x]) {
        if !less(&v[z], &v[y]) {
            return;
        }
        v.swap(y, z);
        if less(&v[y], &v[x]) {
            v.swap(x, y);
        }
        return;
    }
    if less(&v[z], &v[y]) {
        v.swap(x, z);
        return;
    }
    v.swap(x, y);
    if less(&v[z], &v[y]) {
        v.swap(y, z);
    }
}

fn sort4<T>(v: &mut [T], a: usize, b: usize, c: usize, d: usize, less: &dyn Fn(&T, &T) -> bool) {
    sort3(v, a, b, c, less);
    if less(&v[d], &v[c]) {
        v.swap(c, d);
        if less(&v[c], &v[b]) {
            v.swap(b, c);
            if less(&v[b], &v[a]) {
                v.swap(a, b);
            }
        }
    }
}

fn sort5<T>(v: &mut [T], a: usize, b: usize, c: usize, d: usize, e: usize, less: &dyn Fn(&T, &T) -> bool) {
    sort4(v, a, b, c, d, less);
    if less(&v[e], &v[d]) {
        v.swap(d, e);
        if less(&v[d], &v[c]) {
            v.swap(c, d);
            if less(&v[c], &v[b]) {
                v.swap(b, c);
                if less(&v[b], &v[a]) {
                    v.swap(a, b);
                }
            }
        }
    }
}

/// Moves v[i] down to where the insertion scan stops (guarded by `first` unless `unguarded`).
fn insert<T>(v: &mut [T], first: usize, i: usize, less: &dyn Fn(&T, &T) -> bool, unguarded: bool) {
    let mut pos = i - 1;
    while (unguarded || pos != first) && less(&v[i], &v[pos - 1]) {
        pos -= 1;
    }
    v[pos..=i].rotate_right(1);
}

fn insertion_sort<T>(v: &mut [T], first: usize, last: usize, less: &dyn Fn(&T, &T) -> bool, unguarded: bool) {
    for i in first + 1..last {
        if less(&v[i], &v[i - 1]) {
            insert(v, first, i, less, unguarded);
        }
    }
}

fn insertion_sort_incomplete<T>(v: &mut [T], first: usize, last: usize, less: &dyn Fn(&T, &T) -> bool) -> bool {
    match last - first {
        0 | 1 => return true,
        2 => {
            if less(&v[last - 1], &v[first]) {
                v.swap(first, last - 1);
            }
            return true;
        }
        3 => {
            sort3(v, first, first + 1, last - 1, less);
            return true;
        }
        4 => {
            sort4(v, first, first + 1, first + 2, last - 1, less);
            return true;
        }
        5 => {
            sort5(v, first, first + 1, first + 2, first + 3, last - 1, less);
            return true;
        }
        _ => {}
    }
    sort3(v, first, first + 1, first + 2, less);
    let mut count = 0;
    for i in first + 3..last {
        if less(&v[i], &v[i - 1]) {
            insert(v, first, i, less, false);
            count += 1;
            if count == 8 {
                return i + 1 == last;
            }
        }
    }
    true
}

fn partition_equals_on_right<T>(v: &mut [T], begin: usize, end: usize, less: &dyn Fn(&T, &T) -> bool) -> (usize, bool) {
    let (mut first, mut last) = (begin, end);
    loop {
        first += 1;
        if !less(&v[first], &v[begin]) {
            break;
        }
    }
    if begin == first - 1 {
        while first < last {
            last -= 1;
            if less(&v[last], &v[begin]) {
                break;
            }
        }
    } else {
        loop {
            last -= 1;
            if less(&v[last], &v[begin]) {
                break;
            }
        }
    }
    let already = first >= last;
    while first < last {
        v.swap(first, last);
        loop {
            first += 1;
            if !less(&v[first], &v[begin]) {
                break;
            }
        }
        loop {
            last -= 1;
            if less(&v[last], &v[begin]) {
                break;
            }
        }
    }
    v.swap(begin, first - 1);
    (first - 1, already)
}

fn partition_equals_on_left<T>(v: &mut [T], begin: usize, end: usize, less: &dyn Fn(&T, &T) -> bool) -> usize {
    let (mut first, mut last) = (begin, end);
    if less(&v[begin], &v[last - 1]) {
        loop {
            first += 1;
            if less(&v[begin], &v[first]) {
                break;
            }
        }
    } else {
        first += 1;
        while first < last && !less(&v[begin], &v[first]) {
            first += 1;
        }
    }
    if first < last {
        loop {
            last -= 1;
            if !less(&v[begin], &v[last]) {
                break;
            }
        }
    }
    while first < last {
        v.swap(first, last);
        loop {
            first += 1;
            if less(&v[begin], &v[first]) {
                break;
            }
        }
        loop {
            last -= 1;
            if !less(&v[begin], &v[last]) {
                break;
            }
        }
    }
    v.swap(begin, first - 1);
    first
}

fn introsort<T>(v: &mut [T], mut first: usize, mut last: usize, less: &dyn Fn(&T, &T) -> bool, mut depth: usize, mut leftmost: bool) {
    loop {
        let len = last - first;
        match len {
            0 | 1 => return,
            2 => {
                if less(&v[last - 1], &v[first]) {
                    v.swap(first, last - 1);
                }
                return;
            }
            3 => return sort3(v, first, first + 1, last - 1, less),
            4 => return sort4(v, first, first + 1, first + 2, last - 1, less),
            5 => return sort5(v, first, first + 1, first + 2, first + 3, last - 1, less),
            _ => {}
        }
        if len < 24 {
            return insertion_sort(v, first, last, less, !leftmost);
        }
        if depth == 0 {
            // libc++ falls back to heap sort here; the reports are far too short to get this deep
            return insertion_sort(v, first, last, less, false);
        }
        depth -= 1;
        let half = len / 2;
        if len > 128 {
            sort3(v, first, first + half, last - 1, less);
            sort3(v, first + 1, first + half - 1, last - 2, less);
            sort3(v, first + 2, first + half + 1, last - 3, less);
            sort3(v, first + half - 1, first + half, first + half + 1, less);
            v.swap(first, first + half);
        } else {
            sort3(v, first + half, first, last - 1, less);
        }
        if !leftmost && !less(&v[first - 1], &v[first]) {
            first = partition_equals_on_left(v, first, last, less);
            continue;
        }
        let (i, already) = partition_equals_on_right(v, first, last, less);
        if already {
            let fs = insertion_sort_incomplete(v, first, i, less);
            if insertion_sort_incomplete(v, i + 1, last, less) {
                if fs {
                    return;
                }
                last = i;
                continue;
            } else if fs {
                first = i + 1;
                continue;
            }
        }
        introsort(v, first, i, less, depth, leftmost);
        leftmost = false;
        first = i + 1;
    }
}

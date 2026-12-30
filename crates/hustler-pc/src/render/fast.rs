//! Maps by numbers of our own or addresses, looked at for every draw: nobody picks such keys to make them collide, so they need no more than
//! a multiplication. (The standard library's way took 3 % of the recording threads.)
use std::hash::{BuildHasherDefault, Hasher};

pub(crate) type Map<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<Sum>>;

#[derive(Clone, Copy)]
pub(crate) struct Sum(u64);

impl Default for Sum {
    #[inline]
    fn default() -> Sum {
        Sum(0x243f_6a88_85a3_08d3)
    }
}

impl Sum {
    /// Both halves of the product count: the low one alone leaves the low bits of an address on 256 bytes empty, which the maps take their
    /// places from.
    #[inline]
    fn add(&mut self, word: u64) {
        let product = u128::from(self.0 ^ word) * 0x9e37_79b9_7f4a_7c15;
        self.0 = product as u64 ^ (product >> 64) as u64;
    }
}

impl Hasher for Sum {
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        words.iter().for_each(|w| self.add(u64::from_le_bytes(*w)));
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(last));
        }
    }
    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add(n.into());
    }
    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.add(n.into());
    }
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }
    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

/// Rows of numbers and one number for each: a map by such rows that takes no memory of the heap's for a row, as they come and go every frame.
#[derive(Default)]
pub(crate) struct Rows {
    /// Where each row begins in `all`, how long it is, and its number, by its sum.
    places: Map<u64, (u32, u32, u32)>,
    all: Vec<u32>,
}

impl Rows {
    pub(crate) fn clear(&mut self) {
        self.places.clear();
        self.all.clear();
    }

    pub(crate) fn get(&self, row: &[u32]) -> Option<u32> {
        let &(from, long, number) = self.places.get(&Self::sum(row))?;
        // (Two rows of one sum: the later one is known.)
        (self.all[from as usize..][..long as usize] == *row).then_some(number)
    }

    pub(crate) fn insert(&mut self, row: &[u32], number: u32) {
        self.places.insert(Self::sum(row), (self.all.len() as u32, row.len() as u32, number));
        self.all.extend_from_slice(row);
    }

    fn sum(row: &[u32]) -> u64 {
        let mut sum = Sum::default();
        sum.add(row.len() as u64);
        let (pairs, last) = row.as_chunks::<2>();
        pairs.iter().for_each(|&[a, b]| sum.add(u64::from(a) | u64::from(b) << 32));
        last.iter().for_each(|&a| sum.add(a.into()));
        sum.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_has_the_number_it_was_given_last() {
        let mut rows = Rows::default();
        let row = |i: u32| (0..i % 9).map(|k| i * 7 + k).chain([i]).collect::<Vec<_>>();
        (0..5000).for_each(|i| rows.insert(&row(i), i));
        assert!((0..5000).all(|i| rows.get(&row(i)) == Some(i)));
        assert_eq!([rows.get(&[]), rows.get(&[5000]), rows.get(&[1, 0])], [None; 3]);
        rows.insert(&row(17), 3);
        assert_eq!(rows.get(&row(17)), Some(3));
        // (A row of the same sum that is another one is not taken for it.)
        let place = rows.places[&Rows::sum(&row(18))];
        rows.places.insert(Rows::sum(&[1, 2, 3]), place);
        assert_eq!(rows.get(&[1, 2, 3]), None);
        rows.clear();
        assert_eq!(rows.get(&row(17)), None);
    }
    use std::hash::{BuildHasher, Hash};

    fn sum(key: impl Hash) -> u64 {
        BuildHasherDefault::<Sum>::default().hash_one(key)
    }

    /// How many of 4,096 places 4,096 keys come to, by the low bits: about 63 % of them where the places are as good as thrown.
    fn spread(key: impl Fn(u64) -> u64) -> usize {
        (0..4096).map(|i| key(i) & 4095).collect::<std::collections::HashSet<_>>().len()
    }

    #[test]
    fn keys_a_step_apart_come_to_different_places() {
        for step in [1, 16, 32, 256, 0x1_0000, 0x20_0000] {
            let n = spread(|i| sum(0x1_6800_0000 + i * step));
            assert!(n > 2300, "{n} places for addresses {step} apart");
            let n = spread(|i| sum((0x1_6800_0000 + i * step, 256u32)));
            assert!(n > 2300, "{n} places for pairs {step} apart");
        }
        let mut map = Map::default();
        for i in 0..1000u64 {
            map.insert(Box::<[u32]>::from([i as u32, 7, 9]), i);
        }
        assert!((0..1000u64).all(|i| map.get(&[i as u32, 7, 9][..]) == Some(&i)));
        assert_ne!(sum(&[1u8, 2, 3][..]), sum(&[1u8, 2, 3, 0][..]));
    }
}

//! A list of texts of up to 255 bytes.
//!
//! Neighbours often begin with the same bytes, so a text only has what comes
//! after those that it shares with the one before it. The bytes of the list are
//! how many each text shares, how many more it has, and all of these. Every
//! sixteenth text shares nothing: a search begins at one of them.

use alloc::vec::Vec;

use super::column;

/// A text that shares nothing comes every so many.
const RUN: usize = 16;

#[derive(Debug, Clone)]
pub(crate) struct Names<'a> {
    shared: &'a [u8],
    more: &'a [u8],
    bytes: &'a [u8],
    /// Where the texts of each run begin.
    runs: Vec<u32>,
}

/// A text of a list.
#[derive(Debug, Clone)]
pub(crate) struct Text {
    bytes: [u8; 255],
    size: usize,
}

impl Text {
    const EMPTY: Self = Self {
        bytes: [0; 255],
        size: 0,
    };

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.size]
    }

    /// Nothing, if a damaged list has another text.
    pub(crate) fn as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or_default()
    }
}

/// The texts from one on, which only are together in this place.
struct Reader<'a, 'n> {
    names: &'n Names<'a>,
    at: usize,
    start: usize,
    text: Text,
}

impl Reader<'_, '_> {
    /// Go on to the next text.
    fn next(&mut self) -> Option<&[u8]> {
        let shared = usize::from(*self.names.shared.get(self.at)?);
        let more = usize::from(self.names.more[self.at]);
        let end = self.start + more;
        let bytes = self.names.bytes.get(self.start..end)?;
        if shared > self.text.size {
            return None;
        }
        self.text
            .bytes
            .get_mut(shared..shared + more)?
            .copy_from_slice(bytes);
        self.text.size = shared + more;
        self.at += 1;
        self.start = end;
        Some(self.text.as_bytes())
    }
}

impl<'a> Names<'a> {
    /// Take a list of this many texts from the bytes.
    pub(crate) fn read(rest: &mut &'a [u8], count: usize) -> Option<Self> {
        let shared = column::<1>(rest, count)?.as_flattened();
        let more = column::<1>(rest, count)?.as_flattened();
        let mut runs = Vec::with_capacity(count.div_ceil(RUN));
        let mut size = 0_u32;
        for run in more.chunks(RUN) {
            runs.push(size);
            let run = run.iter().map(|more| u32::from(*more));
            size = size.checked_add(run.sum())?;
        }
        let bytes = column::<1>(rest, size as usize)?.as_flattened();
        Some(Self {
            shared,
            more,
            bytes,
            runs,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.shared.len()
    }

    fn run(&self, run: usize) -> Reader<'a, '_> {
        Reader {
            names: self,
            at: run * RUN,
            start: self.runs.get(run).map_or(0, |start| *start as usize),
            text: Text::EMPTY,
        }
    }

    /// The text with this number, or an empty one if the list is damaged.
    pub(crate) fn get(&self, at: usize) -> Text {
        let mut reader = self.run(at / RUN);
        for _ in 0..=at % RUN {
            if reader.next().is_none() {
                return Text::EMPTY;
            }
        }
        reader.text
    }

    /// The numbers of the texts in a sorted list that are the same as this one.
    pub(crate) fn same(&self, wanted: &[u8]) -> impl Iterator<Item = usize> {
        let first = |run: usize| {
            let start = self.runs[run] as usize;
            let end = start + usize::from(self.more[run * RUN]);
            self.bytes.get(start..end).unwrap_or_default()
        };
        // The last run that begins with a smaller text.
        let (mut low, mut high) = (0, self.runs.len());
        while low < high {
            let middle = low.midpoint(high);
            if first(middle) < wanted {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        let mut reader = self.run(low.saturating_sub(1));
        while reader.next().is_some_and(|text| text < wanted) {}
        let is_there = reader.at > 0 && reader.text.as_bytes() == wanted;
        let first = reader.at.saturating_sub(1);
        while is_there && reader.next().is_some_and(|text| text == wanted) {}
        // The reader has gone one too far, except at the end of the list.
        let is_past = reader.text.as_bytes() != wanted;
        first..if is_there {
            reader.at - usize::from(is_past)
        } else {
            first
        }
    }

    /// Whether all texts are there, and each one and the next have this order.
    pub(crate) fn are_sound(&self, order: impl Fn(&[u8], &[u8]) -> bool) -> bool {
        let mut reader = self.run(0);
        let mut last = Text::EMPTY;
        for (at, &shared) in self.shared.iter().enumerate() {
            if at % RUN == 0 && shared != 0 {
                return false;
            }
            let Some(text) = reader.next() else {
                return false;
            };
            let is_after = at == 0 || order(last.as_bytes(), text);
            if !is_after || core::str::from_utf8(text).is_err() {
                return false;
            }
            last = reader.text.clone();
        }
        true
    }
}

/// Write a list of texts. There is none if one is too long.
pub(crate) fn write<'t>(
    texts: impl Iterator<Item = &'t str> + Clone,
    index: &mut Vec<u8>,
) -> Option<()> {
    let mut last = "";
    let mut rows = Vec::with_capacity(texts.size_hint().0);
    for (at, text) in texts.enumerate() {
        let same = last.bytes().zip(text.bytes());
        let same = same.take_while(|(one, other)| one == other).count();
        let shared = if at % RUN == 0 { 0 } else { same };
        let more = &text.as_bytes()[shared..];
        u8::try_from(text.len()).ok()?;
        rows.push((
            u8::try_from(shared).ok()?,
            u8::try_from(more.len()).ok()?,
            more,
        ));
        last = text;
    }
    index.extend(rows.iter().map(|(shared, _, _)| shared));
    index.extend(rows.iter().map(|(_, size, _)| size));
    index.extend(rows.iter().flat_map(|(_, _, more)| *more));
    Some(())
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::vec::Vec;

    use super::{Names, RUN, write};

    #[test]
    fn a_list_gives_its_texts_back() {
        let mut texts: Vec<_> = (0..5 * RUN).map(|n| format!("name-{:03}", n / 3)).collect();
        texts.push("z".repeat(255));
        let mut bytes = Vec::new();
        write(texts.iter().map(|text| &**text), &mut bytes).unwrap();
        let names = Names::read(&mut &bytes[..], texts.len()).unwrap();
        assert!(names.are_sound(|one, next| one <= next));
        assert!(!names.are_sound(|one, next| one < next));
        for (at, text) in texts.iter().enumerate() {
            assert_eq!(names.get(at).as_str(), text);
            let same: Vec<_> = names.same(text.as_bytes()).collect();
            let expected: Vec<_> = (0..texts.len()).filter(|at| texts[*at] == *text).collect();
            assert_eq!(same, expected, "{text}");
        }
        for text in ["", "a", "name-0055", "zz"] {
            assert_eq!(names.same(text.as_bytes()).count(), 0, "{text}");
        }
        assert!(write(["a".repeat(256).as_str()].into_iter(), &mut bytes).is_none());
        let nothing = Names::read(&mut &[][..], 0).unwrap();
        assert_eq!(nothing.same(b"a").count(), 0);
    }
}

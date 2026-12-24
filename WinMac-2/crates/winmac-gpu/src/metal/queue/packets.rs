use super::{Arc, Segment};
use crate::metal::Stream;

enum Part {
    Recorded(Arc<Segment>),
    Resolved(Vec<u64>),
    Sealed(Box<Stream>),
    Barrier,
}

impl Part {
    fn words(&self) -> &[u64] {
        match self {
            Self::Recorded(segment) => segment.stream.words(),
            Self::Resolved(words) => words,
            Self::Sealed(stream) => stream.words(),
            Self::Barrier => &[Stream::BARRIER_WORD],
        }
    }
}

pub(super) struct Packet {
    flat: Vec<u64>,
    parts: Option<Vec<Part>>,
    size: usize,
}

impl Packet {
    pub(super) fn for_batch(reuse: bool, segments: usize, first_words: usize) -> Self {
        Self::new(reuse && (segments > 1 || first_words > 80))
    }

    pub(super) fn new(deferred: bool) -> Self {
        Self {
            flat: Vec::new(),
            parts: deferred.then(Vec::new),
            size: 0,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.size
    }

    pub(super) fn is_empty(&self) -> bool {
        self.size == 0
    }

    pub(super) fn barrier(&mut self) {
        if let Some(parts) = &mut self.parts {
            parts.push(Part::Barrier);
        } else {
            self.flat.push(Stream::BARRIER_WORD);
        }
        self.size += 1;
    }

    pub(super) fn segment(&mut self, segment: &Arc<Segment>) {
        self.size += segment.stream.words().len();
        if let Some(parts) = &mut self.parts {
            parts.push(Part::Recorded(segment.clone()));
        } else {
            self.flat.extend_from_slice(segment.stream.words());
        }
    }

    pub(super) fn resolved(&mut self, words: Vec<u64>) {
        self.size += words.len();
        if let Some(parts) = &mut self.parts {
            parts.push(Part::Resolved(words));
        } else {
            self.flat.extend_from_slice(&words);
        }
    }

    pub(super) fn stream(&mut self, mut stream: Stream) {
        self.size += stream.sealed().len();
        if let Some(parts) = &mut self.parts {
            parts.push(Part::Sealed(Box::new(stream)));
        } else {
            self.flat.extend_from_slice(stream.words());
        }
    }

    pub(super) fn prepend(mut self, mut upload: Stream) -> Self {
        self.size += upload.sealed().len();
        if let Some(parts) = &mut self.parts {
            parts.insert(0, Part::Sealed(Box::new(upload)));
        } else {
            let mut combined = Vec::with_capacity(self.size);
            combined.extend_from_slice(upload.words());
            combined.extend_from_slice(&self.flat);
            self.flat = combined;
        }
        self
    }

    pub(super) fn join(&mut self, next: Self) {
        self.barrier();
        self.size += next.size;
        match (&mut self.parts, next.parts) {
            (Some(parts), Some(more)) => {
                parts.extend(more);
            }
            (Some(parts), None) => parts.push(Part::Resolved(next.flat)),
            (None, Some(more)) => {
                let mut parts = vec![Part::Resolved(std::mem::take(&mut self.flat))];
                parts.extend(more);
                self.parts = Some(parts);
            }
            (None, None) => self.flat.extend_from_slice(&next.flat),
        }
    }

    pub(super) fn payload<'a>(&'a self, scratch: &'a mut Vec<u64>) -> &'a [u64] {
        let Some(parts) = &self.parts else {
            return &self.flat;
        };
        if let [only] = parts.as_slice() {
            return only.words();
        }
        scratch.clear();
        scratch.reserve(self.size);
        for part in parts {
            scratch.extend_from_slice(part.words());
        }
        debug_assert_eq!(self.size, scratch.len());
        scratch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_sealed_segment_borrows_its_recording() {
        let mut segment = Segment::default();
        for _ in 0..8 {
            segment.stream.dispatch(1, [1; 3], (2, 3), &[7; 16], [1; 3]);
        }
        let address = segment.stream.sealed().as_ptr();
        let mut packet = Packet::for_batch(true, 1, segment.stream.words().len());
        packet.segment(&Arc::new(segment));
        let mut scratch = Vec::new();
        assert_eq!(packet.payload(&mut scratch).as_ptr(), address);
        assert_eq!(packet.len(), 96);
        assert!(scratch.is_empty());
    }

    #[test]
    fn tiny_single_batches_keep_the_flat_path() {
        assert!(Packet::for_batch(true, 1, 80).parts.is_none());
        assert!(Packet::for_batch(true, 1, 81).parts.is_some());
        assert!(Packet::for_batch(true, 2, 80).parts.is_some());
        assert!(Packet::for_batch(false, 2, 1024).parts.is_none());
    }

    #[test]
    fn uploads_fixups_and_barriers_match_in_all_modes() {
        let mut segment = Segment::default();
        segment.stream.dispatch(1, [2; 3], (3, 4), &[5; 32], [6; 3]);
        segment.stream.sealed();
        let segment = Arc::new(segment);
        let mut scratch = vec![999; 100];
        let mut upload = Stream::default();
        upload.fill(9, 0, 8, 2);
        let mut expected = upload.sealed().to_vec();
        expected.extend_from_slice(segment.stream.words());
        expected.extend_from_slice(&[Stream::BARRIER_WORD, 21, 22, Stream::BARRIER_WORD, 23]);
        for first in [false, true] {
            for second in [false, true] {
                let mut packet = Packet::new(first);
                packet.segment(&segment);
                let mut prefix = Stream::default();
                prefix.fill(9, 0, 8, 2);
                let mut packet = packet.prepend(prefix);
                let mut next = Packet::new(second);
                next.resolved(vec![21, 22]);
                next.barrier();
                next.resolved(vec![23]);
                packet.join(next);
                assert_eq!(packet.len(), expected.len());
                assert_eq!(packet.payload(&mut scratch), expected);
            }
        }
    }

    #[test]
    fn prelude_and_empty_packets_reuse_scratch_without_stale_words() {
        let mut scratch = vec![99; 32];
        for reuse in [false, true] {
            let mut packet = Packet::new(reuse);
            assert!(packet.payload(&mut scratch).is_empty());
            let mut prelude = Stream::default();
            prelude.fill(7, 0, 4, 3);
            let mut expected = prelude.sealed().to_vec();
            packet.stream(prelude);
            packet.resolved(vec![41, 42]);
            expected.extend_from_slice(&[41, 42]);
            assert_eq!(packet.payload(&mut scratch), expected);
        }
    }

    #[test]
    #[ignore = "release-mode CPU timing, no GPU submission"]
    fn packet_assembly_timing() {
        use std::hint::black_box;
        use std::time::Instant;

        for (count, fills, merge) in [
            (1, 16, false),
            (1, 2048, false),
            (4, 2048, false),
            (4, 2048, true),
        ] {
            let segments: Vec<_> = (0..count)
                .map(|index| {
                    let mut segment = Segment::default();
                    for offset in 0..fills {
                        segment.stream.fill(index + 1, offset * 4, 4, 1);
                    }
                    segment.stream.sealed();
                    Arc::new(segment)
                })
                .collect();
            let mut scratch = Vec::new();
            let mut run = |reuse: bool| {
                let mut packet = Packet::for_batch(
                    reuse,
                    if merge { 1 } else { segments.len() },
                    segments[0].stream.words().len(),
                );
                packet.segment(&segments[0]);
                for segment in &segments[1..] {
                    if merge {
                        let mut next = Packet::for_batch(reuse, 1, segment.stream.words().len());
                        next.segment(segment);
                        packet.join(next);
                    } else {
                        packet.barrier();
                        packet.segment(segment);
                    }
                }
                black_box(packet.payload(&mut scratch));
            };
            let iterations = if fills < 100 { 100_000 } else { 2000 };
            let mut samples = [Vec::new(), Vec::new()];
            for round in 0..=12 {
                for reuse in [round % 2 == 0, round % 2 != 0] {
                    let start = Instant::now();
                    for _ in 0..iterations {
                        run(black_box(reuse));
                    }
                    if round > 0 {
                        samples[usize::from(reuse)].push(start.elapsed().as_nanos() / iterations);
                    }
                }
            }
            for sample in &mut samples {
                sample.sort_unstable();
            }
            println!("segments={count} fills={fills} merge={merge} ns/batch off/on={samples:?}");
        }
    }
}

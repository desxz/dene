//! Small scoped-thread chunk helper shared by the hot parallel paths
//! (directory walks, cloning, capture, placement, line stats).

/// Run `f` over contiguous chunks of `items` across up to `workers`
/// scoped threads, returning each chunk's result in input order.
/// Runs inline for empty/single-worker inputs to skip thread setup.
pub(crate) fn map_chunks<T, R, F>(items: &[T], workers: usize, f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&[T]) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    let workers = workers.clamp(1, items.len());
    if workers == 1 {
        return vec![f(items)];
    }
    let chunk = items.len().div_ceil(workers).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(chunk)
            .map(|part| scope.spawn(|| f(part)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("parallel worker panicked"))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_chunks_handles_empty_single_and_many() {
        let empty: Vec<u32> = Vec::new();
        let got: Vec<usize> = map_chunks(&empty, 4, |part| part.len());
        assert!(got.is_empty());
        let one = [7u32];
        let got = map_chunks(&one, 8, |part| {
            part.iter().map(|v| v * 2).collect::<Vec<_>>()
        });
        assert_eq!(got, vec![vec![14]]);
        let many: Vec<u32> = (0..100).collect();
        let got = map_chunks(&many, 4, |part| part.iter().sum::<u32>());
        assert_eq!(got.len(), 4.min(many.len()));
        assert_eq!(got.into_iter().sum::<u32>(), many.iter().sum::<u32>());
    }
}

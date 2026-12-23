//! Reduces a failing sequence until no single step can be dropped or simplified.

/// Removes chunks of halving size, then replaces steps with `simpler` ones,
/// until neither keeps `fails` true. `steps` must fail.
pub(super) fn shrink<T: Clone>(
    mut steps: Vec<T>,
    simpler: impl Fn(&T) -> Option<T>,
    mut fails: impl FnMut(&[T]) -> bool,
) -> Vec<T> {
    loop {
        let mut reduced = false;
        let mut chunk = steps.len().div_ceil(2);
        while chunk > 0 {
            let mut start = 0;
            while start < steps.len() {
                let end = (start + chunk).min(steps.len());
                let mut candidate = steps.clone();
                candidate.drain(start..end);
                if fails(&candidate) {
                    steps = candidate;
                    reduced = true;
                } else {
                    start = end;
                }
            }
            chunk /= 2;
        }
        for index in 0..steps.len() {
            if let Some(step) = simpler(&steps[index]) {
                let mut candidate = steps.clone();
                candidate[index] = step;
                if fails(&candidate) {
                    steps = candidate;
                    reduced = true;
                }
            }
        }
        if !reduced {
            return steps;
        }
    }
}

#[test]
fn shrinking_keeps_only_the_steps_a_failure_needs() {
    let fails = |steps: &[u8]| {
        let first = steps.iter().position(|step| *step >= 7);
        first.is_some_and(|first| steps[first..].contains(&3))
    };
    let steps: Vec<u8> = vec![1, 3, 9, 2, 8, 5, 3, 3, 1, 7];
    assert!(fails(&steps));
    let simpler = |step: &u8| (*step > 0).then(|| step - 1);
    assert_eq!(shrink(steps, simpler, fails), [7, 3]);
}

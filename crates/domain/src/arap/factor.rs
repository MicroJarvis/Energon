//! Sparse right-looking LDLᵀ of the free principal Laplacian.
use super::*;
use std::collections::BTreeMap;

pub(super) struct Factor {
    diagonal: Vec<f64>,
    columns: Vec<Vec<(usize, f64)>>,
}

// Charge the entire request, even when many disconnected patches are built.
#[derive(Default)]
pub(super) struct Budget {
    entries: usize,
    work: u64,
}

impl Factor {
    pub(super) fn build(
        adjacency: &[Vec<(usize, f64)>],
        free: usize,
        budget: &mut Budget,
    ) -> Result<Self> {
        let mut a = vec![BTreeMap::new(); free];
        let mut diagonal = vec![0.; free];
        let mut max_row = 0f64;
        for i in 0..free {
            for &(j, w) in &adjacency[i] {
                diagonal[i] += w;
                if i < j && j < free {
                    a[i].insert(j, -w);
                }
            }
            let off_diagonal: f64 = adjacency[i]
                .iter()
                .filter(|&&(j, _)| j < free)
                .map(|&(_, w)| w)
                .sum();
            max_row = max_row.max(diagonal[i] + off_diagonal);
        }
        let mut columns = Vec::with_capacity(free);
        budget.entries += a.iter().map(BTreeMap::len).sum::<usize>();
        for k in 0..free {
            let d = diagonal[k];
            if !d.is_finite() || d <= 1e-12 * max_row {
                return Err(Error::IllConditioned);
            }
            if budget.entries > 4_000_000 {
                return Err(Error::Limit);
            }
            let mut column: Vec<_> = std::mem::take(&mut a[k]).into_iter().collect();
            let n = column.len() as u64;
            budget.work += n * (n + 1) / 2;
            if budget.work > 100_000_000 {
                return Err(Error::Limit);
            }
            for i in 0..column.len() {
                let (r, x) = column[i];
                let l = x / d;
                diagonal[r] -= l * x;
                for &(s, y) in &column[i + 1..] {
                    *a[r].entry(s).or_insert_with(|| {
                        budget.entries += 1;
                        0.
                    }) -= l * y;
                    if budget.entries > 4_000_000 {
                        return Err(Error::Limit);
                    }
                }
                column[i].1 = l;
            }
            columns.push(column);
        }
        let factor = Self { diagonal, columns };
        // The inverse of a grounded positive graph Laplacian is nonnegative.
        // Solving A x = 1 therefore gives its absolute row sums.
        let mut sums = vec![[1.; 3]; free];
        factor.solve(&mut sums);
        if sums
            .iter()
            .any(|p| !(0.0..=1e10).contains(&(p[0] * max_row)))
        {
            return Err(Error::IllConditioned);
        }
        Ok(factor)
    }

    pub(super) fn solve(&self, b: &mut [Point]) {
        for (i, col) in self.columns.iter().enumerate() {
            for &(j, l) in col {
                b[j] = sub(b[j], scale(b[i], l));
            }
        }
        for (i, col) in self.columns.iter().enumerate().rev() {
            b[i] = scale(b[i], self.diagonal[i].recip());
            for &(j, l) in col {
                b[i] = sub(b[i], scale(b[j], l));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn singular_ill_conditioned_and_residual() {
        assert!(matches!(
            Factor::build(&[vec![(1, 1.)], vec![(0, 1.)]], 2, &mut Budget::default()),
            Err(Error::IllConditioned)
        ));
        // Both pivots positive. The infinity condition is > 1e10.
        assert!(matches!(
            Factor::build(
                &[vec![(1, 1.), (2, 1e-10)], vec![(0, 1.)]],
                2,
                &mut Budget::default()
            ),
            Err(Error::IllConditioned)
        ));
        let f = Factor::build(
            &[
                vec![(1, 1.), (2, 1.), (3, 1.)],
                vec![(0, 1.), (3, 1.)],
                vec![(0, 1.)],
            ],
            3,
            &mut Budget::default(),
        )
        .unwrap();
        let mut x = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let b = x;
        f.solve(&mut x);
        let ax = [
            sub(sub(scale(x[0], 3.), x[1]), x[2]),
            sub(scale(x[1], 2.), x[0]),
            sub(x[2], x[0]),
        ];
        for (a, b) in ax.into_iter().zip(b) {
            assert!(norm(sub(a, b)) < 1e-14);
        }
    }
}

/// How a [`Smooth`] kernel moves towards the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SmoothKind {
    /// `e + α (x − e)`, `α = 2/(n+1)`.
    Ema,
    /// Wilder: `r + (x − r)/n`.
    Rma,
}

/// `EMA(x, n)` or `RMA(x, n)`, seeded by the SMA of the first `n` values.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Smooth {
    kind: SmoothKind,
    n: usize,
    alpha: f64,
    /// Committed values so far, saturating at `n`.
    count: usize,
    /// Sum of the first values until seeded, then the committed average.
    acc: f64,
}

impl Smooth {
    pub(crate) fn new(kind: SmoothKind, n: usize) -> Self {
        let n = n.max(1);
        Self {
            kind,
            n,
            alpha: 2.0 / (n as f64 + 1.0),
            count: 0,
            acc: 0.0,
        }
    }

    pub(crate) fn ema(n: usize) -> Self {
        Self::new(SmoothKind::Ema, n)
    }

    pub(crate) fn rma(n: usize) -> Self {
        Self::new(SmoothKind::Rma, n)
    }

    fn step(&self, x: f64) -> f64 {
        if self.count < self.n {
            // Seeding: the SMA of the first n values.
            if self.count + 1 == self.n {
                (self.acc + x) / self.n as f64
            } else {
                f64::NAN
            }
        } else {
            match self.kind {
                SmoothKind::Ema => self.acc + self.alpha * (x - self.acc),
                SmoothKind::Rma => self.acc + (x - self.acc) / self.n as f64,
            }
        }
    }

    pub(crate) fn peek(&self, x: f64) -> f64 {
        if x.is_nan() { f64::NAN } else { self.step(x) }
    }

    pub(crate) fn push(&mut self, x: f64) {
        if x.is_nan() {
            return;
        }
        if self.count + 1 < self.n {
            self.acc += x;
        } else {
            self.acc = self.step(x);
        }
        self.count = (self.count + 1).min(self.n);
    }
}

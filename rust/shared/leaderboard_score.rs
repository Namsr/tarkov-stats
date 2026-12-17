// Use the same math implementation for the native publisher and the server-side WASM scorer.
pub(crate) fn metric(value: f64) -> bool {
    value.is_finite() && value >= 0.0
}

pub(crate) fn count(value: f64) -> bool {
    metric(value) && value <= 9_007_199_254_740_991.0 && value.fract() == 0.0
}

pub(crate) struct Formula {
    weights: [f64; 3],
    smoothing: f64,
    prior_kills: f64,
    prior_deaths: f64,
    bases: [f64; 3],
}

impl Formula {
    pub(crate) fn new(f: &[f64]) -> Option<Self> {
        let [kw, dw, rw, m, t0, k0, d0] = f else {
            return None;
        };
        if !f.iter().copied().all(metric)
            || (kw + dw + rw - 1.0).abs() > 4.0 * f64::EPSILON
            || *m <= 0.0
            || *t0 <= 0.0
            || *k0 <= 0.0
            || *d0 <= 0.0
        {
            return None;
        }
        Some(Self {
            weights: [*kw, *dw, *rw],
            smoothing: *m,
            prior_kills: m * k0,
            prior_deaths: m * d0,
            bases: [libm::log1p(*t0), libm::log1p(k0 / d0), libm::log1p(*k0)],
        })
    }

    pub(crate) fn score(&self, raids: f64, kills: f64, deaths: f64, hours: f64) -> f64 {
        if !metric(deaths) || !metric(hours) {
            return f64::NAN;
        }
        let [kw, dw, rw] = self.weights;
        let [t0, kd0, k0] = self.bases;
        let adjusted = kills + self.prior_kills;
        let base = 100.0
            * (kw * libm::log1p(kills) / t0
                + dw * libm::log1p(adjusted / (deaths + self.prior_deaths)) / kd0
                + rw * libm::log1p(adjusted / (raids + self.smoothing)) / k0);
        let result = base * (hours / (hours + 10.0));
        if metric(result) { result } else { f64::NAN }
    }
}

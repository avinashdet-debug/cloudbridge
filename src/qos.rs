//! Latency-Aware Smart Auto-QoS.
//! Smoothly eases download speed when RTT spikes (video calls, browsing, gaming)
//! and ramps back up to 100% as soon as latency returns to baseline.

#[derive(Debug, Clone)]
pub struct QosController {
    baseline_ms: Option<f64>,
    current_factor: f64, // 0.35 ..= 1.00
    last_note: String,
}

impl Default for QosController {
    fn default() -> Self {
        Self {
            baseline_ms: None,
            current_factor: 1.0,
            last_note: "QoS: Full speed".to_string(),
        }
    }
}

impl QosController {
    /// Updates the QoS throttle factor from a fresh RTT sample in milliseconds.
    /// Returns the new factor in `[0.35, 1.0]`.
    pub fn update(&mut self, rtt_ms: f64) -> f64 {
        if !rtt_ms.is_finite() || rtt_ms <= 0.0 {
            return self.current_factor;
        }
        let base = match self.baseline_ms {
            Some(b) => {
                // Baseline adapts slowly downward to reflect true idle RTT.
                let next = if rtt_ms < b {
                    b * 0.7 + rtt_ms * 0.3
                } else {
                    b * 0.98 + rtt_ms * 0.02
                };
                next.clamp(10.0, 2000.0)
            }
            None => rtt_ms.clamp(10.0, 2000.0),
        };
        self.baseline_ms = Some(base);

        let ratio = rtt_ms / base;
        if rtt_ms > 120.0 && ratio >= 2.5 {
            self.current_factor = (self.current_factor * 0.65).max(0.35);
            self.last_note = format!(
                "QoS: Eased to {:.0}% (ping {:.0}ms vs {:.0}ms)",
                self.current_factor * 100.0,
                rtt_ms,
                base
            );
        } else if ratio <= 1.45 || rtt_ms <= 70.0 {
            self.current_factor = (self.current_factor + 0.25).min(1.0);
            self.last_note = if self.current_factor >= 0.99 {
                format!("QoS: Full speed ({:.0}ms)", rtt_ms)
            } else {
                format!(
                    "QoS: Recovering {:.0}% ({:.0}ms)",
                    self.current_factor * 100.0,
                    rtt_ms
                )
            };
        }
        self.current_factor
    }

    pub fn note(&self) -> &str {
        &self.last_note
    }

    pub fn factor(&self) -> f64 {
        self.current_factor
    }

    pub fn reset(&mut self) {
        self.current_factor = 1.0;
        self.last_note = "QoS: Off".to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eases_on_latency_spike_and_recovers_when_quiet() {
        let mut q = QosController::default();
        assert!((q.update(30.0) - 1.0).abs() < 0.001);
        let spiked = q.update(220.0);
        assert!(spiked < 0.7, "expected throttle on RTT spike, got {}", spiked);
        let rec1 = q.update(35.0);
        let rec2 = q.update(32.0);
        assert!(rec1 > spiked);
        assert!(rec2 >= rec1);
        assert!((q.factor() - 1.0).abs() < 0.05 || rec2 > 0.85);
    }
}

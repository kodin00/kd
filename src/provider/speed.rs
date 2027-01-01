//! How fast a model writes, measured only where that is honest.

use std::time::Duration;

/// Shorter than this, buffering decides the number, not the model.
const SHORTEST: Duration = Duration::from_millis(200);

/// Adds up the time in which a model was writing. Moments count from any fixed point.
#[derive(Debug, Default)]
pub struct Meter {
    /// First and latest sign of life of the running stretch.
    stretch: Option<(Duration, Duration)>,
    written: Duration,
    /// Tokens went into something that was not seen being written.
    blind: bool,
}

impl Meter {
    /// Text or a thought streamed in.
    pub fn wrote(&mut self, now: Duration) {
        let start = self.stretch.map_or(now, |(start, _)| start);
        self.stretch = Some((start, now));
    }

    /// A tool call arrived, which ends the writing. Running the tool is not writing.
    pub fn called_tool(&mut self, now: Duration) {
        match self.stretch.take() {
            Some((start, _)) => self.written += now.saturating_sub(start),
            None => self.blind = true,
        }
    }

    /// Output tokens per second since the last call, or nothing when it cannot be told.
    pub fn finish(&mut self, tokens: u64) -> Option<f64> {
        let Self {
            stretch,
            written,
            blind,
        } = std::mem::take(self);
        let rest = stretch.map_or(Duration::ZERO, |(start, end)| end.saturating_sub(start));
        let took = written + rest;
        if blind || tokens == 0 || took < SHORTEST {
            return None;
        }
        Some(tokens as f64 / took.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn tool_time_does_not_count() {
        let mut meter = Meter::default();
        meter.wrote(at(1_000));
        meter.wrote(at(1_200));
        meter.called_tool(at(1_500));
        meter.wrote(at(9_000));
        meter.wrote(at(9_500));
        assert_eq!(meter.finish(100), Some(100.0));
        // Each measurement starts from nothing.
        assert_eq!(meter.finish(100), None);
    }

    #[test]
    fn says_nothing_rather_than_something_wrong() {
        let mut meter = Meter::default();
        meter.wrote(at(0));
        meter.wrote(at(100));
        assert_eq!(meter.finish(50), None, "too short");
        meter.wrote(at(0));
        meter.wrote(at(1_000));
        assert_eq!(meter.finish(0), None, "no tokens");
        // A second call right after the first: nobody saw it being written.
        meter.wrote(at(0));
        meter.called_tool(at(1_000));
        meter.called_tool(at(1_100));
        assert_eq!(meter.finish(50), None, "unseen tool call");
    }
}

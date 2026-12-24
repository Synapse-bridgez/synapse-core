//! Multi-source oracle quorum and failover handling for swap pricing (#1462).
//!
//! A [`PriceSource`] is one redundant feed of an asset pair's price. The
//! [`OracleQuorum`] queries every configured source, discards unavailable and
//! stale observations, and only returns a usable price when at least
//! `min_agreeing_sources` observations agree within `tolerance_bps`.
//!
//! When the quorum cannot be met the aggregator degrades instead of serving an
//! unverified price: it widens the spread, restricts quoting to a single
//! source, or halts quoting entirely, and emits an [`OracleEvent`] so operators
//! can alert on failover and divergence.

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use sqlx::types::BigDecimal;
use std::fmt;
use std::sync::Arc;

/// Default staleness threshold, in seconds, for oracle observations.
///
/// Preserves the historical hard-coded behaviour; operators can override it via
/// the `SWAP_ORACLE_MAX_STALENESS_SECS` configuration key.
pub const DEFAULT_MAX_STALENESS_SECS: i64 = 30;

/// One observation returned by a [`PriceSource`].
#[derive(Debug, Clone, PartialEq)]
pub struct PriceObservation {
    /// Source identifier, for logs/metrics.
    pub source: String,
    /// Mid price of the pair, expressed as quote-per-base.
    pub price: BigDecimal,
    /// When the source says the price was last updated.
    pub observed_at: DateTime<Utc>,
}

/// A redundant price feed for a single asset pair.
#[async_trait]
pub trait PriceSource: Send + Sync {
    /// Short identifier for logs/metrics (e.g. `"primary"`, `"secondary"`).
    fn name(&self) -> &str;

    /// Fetch the current observation. Errors mean the source is unavailable.
    async fn fetch(&self, base: &str, quote: &str) -> Result<PriceObservation, PriceSourceError>;
}

/// Error returned by a [`PriceSource`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PriceSourceError {
    /// The source could not be reached or timed out.
    #[error("price source unavailable: {0}")]
    Unavailable(String),
    /// The source answered but the payload was unusable.
    #[error("price source returned an invalid price: {0}")]
    Invalid(String),
}

/// Error returned when an incoming oracle price is rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OraclePriceError {
    /// The parsed price was not finite (e.g. `NaN`, `+inf`, `-inf`).
    #[error("oracle price is not finite: {0}")]
    NotFinite(String),
    /// The parsed price was zero or negative.
    #[error("oracle price must be strictly positive: {0}")]
    NotPositive(String),
}

/// Validate a raw price string and convert it into a [`BigDecimal`].
///
/// Rejects values that fail to parse, are non-finite (`NaN`, `+inf`, `-inf`),
/// or are not strictly greater than zero.
pub fn validate_price(raw: &str) -> Result<BigDecimal, OraclePriceError> {
    let parsed: f64 = raw
        .trim()
        .parse()
        .map_err(|_| OraclePriceError::NotFinite(raw.to_string()))?;
    if !parsed.is_finite() {
        return Err(OraclePriceError::NotFinite(raw.to_string()));
    }
    if parsed <= 0.0 {
        return Err(OraclePriceError::NotPositive(raw.to_string()));
    }
    BigDecimal::from_str(raw.trim()).map_err(|_| OraclePriceError::NotFinite(raw.to_string()))
}

/// A typed price quote returned by an oracle lookup.
///
/// Callers should use this type rather than a bare `BigDecimal` so that
/// staleness (`quoted_at`) and attribution (`source`) travel with the price
/// value. This is the stable public type for the crate's oracle surface.
#[derive(Debug, Clone, PartialEq)]
pub struct OracleQuote {
    /// Mid price of the pair, expressed as quote-per-base.
    pub price: BigDecimal,
    /// Wall-clock time at which this quote was produced or last updated.
    pub quoted_at: DateTime<Utc>,
    /// Identifier of the price source that produced this quote
    /// (e.g. `"primary"`, `"static"`, `"fallback"`).
    pub source: String,
}

/// Holds the last accepted oracle price for a pair.
#[derive(Debug, Clone)]
pub struct OraclePriceFeed {
    price: BigDecimal,
    /// Timestamp of the last successful `update_from_raw` call, or the
    /// construction time when the feed was seeded with an initial price.
    quoted_at: DateTime<Utc>,
    /// Source identifier recorded at the last successful update.
    source: String,
}

impl OraclePriceFeed {
    /// Build a feed seeded with an initial (already validated) price.
    ///
    /// `source` identifies the feed that provided the initial price
    /// (e.g. `"primary"`, `"static"`).
    pub fn new(initial: BigDecimal, source: impl Into<String>) -> Self {
        Self {
            price: initial,
            quoted_at: Utc::now(),
            source: source.into(),
        }
    }

    /// Return a typed [`OracleQuote`] carrying the current price, its
    /// timestamp, and the source that produced it.
    ///
    /// Prefer this over [`current_price`](Self::current_price) when the caller
    /// needs to reason about staleness or attribution.
    pub fn quote(&self) -> OracleQuote {
        OracleQuote {
            price: self.price.clone(),
            quoted_at: self.quoted_at,
            source: self.source.clone(),
        }
    }

    /// Read the current price as a bare `BigDecimal`.
    ///
    /// Convenience wrapper around [`quote`](Self::quote) for callers that only
    /// need the price scalar. New callers should prefer `quote()` so they also
    /// receive the timestamp and source.
    pub fn current_price(&self) -> BigDecimal {
        self.quote().price
    }

    /// Parse and validate an incoming price, updating the stored price only
    /// when it is finite and strictly positive. Returns the new [`OracleQuote`]
    /// on success, or a typed error — keeping the previous price — on failure.
    ///
    /// `source` identifies the feed providing the update. `quoted_at` is the
    /// wall-clock time to record for the quote; pass `Utc::now()` when the
    /// caller has no better timestamp.
    pub fn update_from_raw(
        &mut self,
        raw: &str,
        source: impl Into<String>,
        quoted_at: DateTime<Utc>,
    ) -> Result<OracleQuote, OraclePriceError> {
        let validated = validate_price(raw)?;
        self.price = validated.clone();
        self.source = source.into();
        self.quoted_at = quoted_at;
        Ok(OracleQuote {
            price: validated,
            quoted_at: self.quoted_at,
            source: self.source.clone(),
        })
    }
}

/// A fixed-price adapter, useful for the primary feed and for tests.
#[derive(Debug, Clone)]
pub struct StaticPriceSource {
    name: String,
    price: BigDecimal,
}

impl StaticPriceSource {
    /// Build a source that always reports `price`.
    pub fn new(name: impl Into<String>, price: BigDecimal) -> Self {
        Self {
            name: name.into(),
            price,
        }
    }
}

#[async_trait]
impl PriceSource for StaticPriceSource {
    fn name(&self) -> &str {
        &self.name
    }

    async fn fetch(&self, _base: &str, _quote: &str) -> Result<PriceObservation, PriceSourceError> {
        Ok(PriceObservation {
            source: self.name.clone(),
            price: self.price.clone(),
            observed_at: Utc::now(),
        })
    }
}

/// A fallback adapter that delegates to an inner source and reports it under a
/// different name, so a secondary/backup feed can be wired without a new type.
#[derive(Debug, Clone)]
pub struct FallbackPriceSource {
    name: String,
    inner: Arc<dyn PriceSource>,
}

impl FallbackPriceSource {
    /// Wrap `inner` and report it as `name`.
    pub fn new(name: impl Into<String>, inner: Arc<dyn PriceSource>) -> Self {
        Self {
            name: name.into(),
            inner,
        }
    }
}

#[async_trait]
impl PriceSource for FallbackPriceSource {
    fn name(&self) -> &str {
        &self.name
    }

    async fn fetch(&self, base: &str, quote: &str) -> Result<PriceObservation, PriceSourceError> {
        let mut obs = self.inner.fetch(base, quote).await?;
        obs.source = self.name.clone();
        Ok(obs)
    }
}

/// Quorum configuration.
#[derive(Debug, Clone)]
pub struct QuorumConfig {
    /// Minimum number of sources that must agree for a price to be usable.
    pub min_agreeing_sources: usize,
    /// Maximum relative deviation, in basis points, between agreeing sources.
    pub tolerance_bps: u32,
    /// Observations older than this are treated as stale.
    pub max_staleness: Duration,
    /// Spread widening applied in degraded mode, in basis points.
    pub degraded_spread_widen_bps: u32,
}

impl Default for QuorumConfig {
    fn default() -> Self {
        Self {
            min_agreeing_sources: 2,
            tolerance_bps: 50,
            max_staleness: Duration::seconds(DEFAULT_MAX_STALENESS_SECS),
            degraded_spread_widen_bps: 100,
        }
    }
}

impl QuorumConfig {
    /// Build a config from the operator-supplied staleness threshold, in
    /// seconds, keeping the other quorum defaults.
    ///
    /// `max_staleness_secs` is expected to be validated at startup (positive
    /// and numeric); a non-positive value falls back to the documented default
    /// so the aggregator never treats every observation as stale.
    pub fn with_max_staleness_secs(max_staleness_secs: i64) -> Self {
        let secs = if max_staleness_secs > 0 {
            max_staleness_secs
        } else {
            DEFAULT_MAX_STALENESS_SECS
        };
        Self {
            max_staleness: Duration::seconds(secs),
            ..Self::default()
        }
    }
}

/// Degraded-mode behaviour when the quorum cannot be met.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DegradedMode {
    /// Serve the best single source with a widened spread.
    WidenSpread { widen_bps: u32 },
    /// Serve the best single source but restrict quoting to it.
    Restrict,
    /// Do not quote at all.
    Halt,
}

/// Why the aggregator degraded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DegradedReason {
    /// Too few sources answered.
    Unavailable,
    /// Sources answered but their observations were too old.
    Stale,
    /// Enough sources answered but they disagreed beyond tolerance.
    Divergent,
}

/// Event emitted on failover or divergence.
#[derive(Debug, Clone, PartialEq)]
pub enum OracleEvent {
    /// The quorum was met; `sources` are the agreeing sources.
    QuorumMet { sources: Vec<String> },
    /// The aggregator fell back to degraded mode.
    Failover {
        reason: DegradedReason,
        mode: DegradedMode,
        sources: Vec<String>,
    },
    /// Sources disagreed beyond tolerance.
    Divergence {
        spread_bps: u32,
        sources: Vec<String>,
    },
}

/// Result of a quorum evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct QuorumOutcome {
    /// The usable price, if any.
    pub price: Option<BigDecimal>,
    /// Sources that contributed to `price`.
    pub sources: Vec<String>,
    /// Degraded mode applied, if the quorum was not met.
    pub degraded: Option<DegradedMode>,
    /// Events emitted during this evaluation.
    pub events: Vec<OracleEvent>,
}

/// Aggregates several [`PriceSource`]s under a [`QuorumConfig`].
pub struct OracleQuorum {
    sources: Vec<Arc<dyn PriceSource>>,
    config: QuorumConfig,
}

impl fmt::Debug for OracleQuorum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OracleQuorum")
            .field("sources", &self.sources.len())
            .field("config", &self.config)
            .finish()
    }
}

impl OracleQuorum {
    /// Build an aggregator over `sources`.
    pub fn new(sources: Vec<Arc<dyn PriceSource>>, config: QuorumConfig) -> Self {
        Self { sources, config }
    }

    /// Query every source and evaluate the quorum for `base`/`quote`.
    pub async fn quote(&self, base: &str, quote: &str) -> QuorumOutcome {
        let now = Utc::now();
        let mut fresh: Vec<PriceObservation> = Vec::new();
        let mut stale = false;

        for source in &self.sources {
            match source.fetch(base, quote).await {
                Ok(obs) if now - obs.observed_at <= self.config.max_staleness => fresh.push(obs),
                Ok(_) => stale = true,
                Err(err) => {
                    tracing::warn!(source = source.name(), error = %err, "price source failed");
                }
            }
        }

        if fresh.len() >= self.config.min_agreeing_sources {
            if let Some(agreeing) = self.agreeing_group(&fresh) {
                let sources = agreeing.iter().map(|o| o.source.clone()).collect();
                return QuorumOutcome {
                    price: Some(median(&agreeing)),
                    sources: sources.clone(),
                    degraded: None,
                    events: vec![OracleEvent::QuorumMet { sources }],
                };
            }
        }

        let reason = if fresh.len() < self.config.min_agreeing_sources {
            if stale {
                DegradedReason::Stale
            } else {
                DegradedReason::Unavailable
            }
        } else {
            DegradedReason::Divergent
        };

        let mut events = Vec::new();
        if reason == DegradedReason::Divergent {
            let spread_bps = self.spread_bps(&fresh);
            events.push(OracleEvent::Divergence {
                spread_bps,
                sources: fresh.iter().map(|o| o.source.clone()).collect(),
            });
        }

        let mode = self.degraded_mode(reason);
        events.push(OracleEvent::Failover {
            reason,
            mode,
            sources: fresh.iter().map(|o| o.source.clone()).collect(),
        });

        let price = match mode {
            DegradedMode::Halt => None,
            DegradedMode::WidenSpread { .. } | DegradedMode::Restrict => {
                fresh.iter().max_by(|a, b| a.price.cmp(&b.price)).map(|o| o.price.clone())
            }
        };

        QuorumOutcome {
            price,
            sources: fresh.iter().map(|o| o.source.clone()).collect(),
            degraded: Some(mode),
            events,
        }
    }

    fn degraded_mode(&self, reason: DegradedReason) -> DegradedMode {
        match reason {
            DegradedReason::Divergent => DegradedMode::WidenSpread {
                widen_bps: self.config.degraded_spread_widen_bps,
            },
            DegradedReason::Stale | DegradedReason::Unavailable => DegradedMode::Restrict,
        }
    }

    fn agreeing_group(&self, fresh: &[PriceObservation]) -> Option<Vec<PriceObservation>> {
        let mut sorted = fresh.to_vec();
        sorted.sort_by(|a, b| a.price.cmp(&b.price));
        let tolerance = BigDecimal::from(self.config.tolerance_bps);
        let base = BigDecimal::from(10_000u32);
        for window in sorted.windows(self.config.min_agreeing_sources) {
            let low = &window[0].price;
            let high = &window[window.len() - 1].price;
            if low.is_zero() {
                continue;
            }
            let diff = (high - low).abs();
            let spread_bps = (&diff * &base) / low;
            if spread_bps <= tolerance {
                return Some(window.to_vec());
            }
        }
        None
    }

    fn spread_bps(&self, fresh: &[PriceObservation]) -> u32 {
        let mut prices: Vec<&BigDecimal> = fresh.iter().map(|o| &o.price).collect();
        prices.sort();
        let (Some(low), Some(high)) = (prices.first(), prices.last()) else {
            return 0;
        };
        if low.is_zero() {
            return 0;
        }
        let diff = (*high - *low).abs();
        let base = BigDecimal::from(10_000u32);
        let spread = (&diff * &base) / *low;
        spread.to_u32().unwrap_or(u32::MAX)
    }
}

fn median(observations: &[PriceObservation]) -> BigDecimal {
    let mut prices: Vec<&BigDecimal> = observations.iter().map(|o| &o.price).collect();
    prices.sort();
    let mid = prices.len() / 2;
    if prices.len() % 2 == 0 {
        let a = prices[mid - 1];
        let b = prices[mid];
        (a + b) / BigDecimal::from(2u32)
    } else {
        prices[mid].clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    /// A source that reports a fixed price with a fixed observation time.
    struct FixedTimeSource {
        name: String,
        price: BigDecimal,
        observed_at: DateTime<Utc>,
    }

    #[async_trait]
    impl PriceSource for FixedTimeSource {
        fn name(&self) -> &str {
            &self.name
        }

        async fn fetch(
            &self,
            _base: &str,
            _quote: &str,
        ) -> Result<PriceObservation, PriceSourceError> {
            Ok(PriceObservation {
                source: self.name.clone(),
                price: self.price.clone(),
                observed_at: self.observed_at,
            })
        }
    }

    fn source(name: &str, price: &str, age_secs: i64) -> Arc<dyn PriceSource> {
        Arc::new(FixedTimeSource {
            name: name.to_string(),
            price: BigDecimal::from_str(price).unwrap(),
            observed_at: Utc::now() - Duration::seconds(age_secs),
        })
    }

    #[test]
    fn default_preserves_historical_threshold() {
        assert_eq!(
            QuorumConfig::default().max_staleness,
            Duration::seconds(DEFAULT_MAX_STALENESS_SECS)
        );
        assert_eq!(DEFAULT_MAX_STALENESS_SECS, 30);
    }

    #[test]
    fn with_max_staleness_secs_uses_configured_value() {
        let config = QuorumConfig::with_max_staleness_secs(120);
        assert_eq!(config.max_staleness, Duration::seconds(120));
    }

    #[tokio::test]
    async fn feed_older_than_configured_threshold_is_rejected() {
        let config = QuorumConfig::with_max_staleness_secs(10);
        let quorum = OracleQuorum::new(
            vec![
                source("primary", "100", 30),
                source("secondary", "100", 30),
            ],
            config,
        );
        let outcome = quorum.quote("BTC", "USD").await;
        assert!(outcome.price.is_none());
        assert!(outcome
            .events
            .iter()
            .any(|e| matches!(e, OracleEvent::Failover { reason: DegradedReason::Stale, .. })));
    }

    #[tokio::test]
    async fn feed_inside_configured_threshold_is_accepted() {
        let config = QuorumConfig::with_max_staleness_secs(60);
        let quorum = OracleQuorum::new(
            vec![
                source("primary", "100", 30),
                source("secondary", "100", 30),
            ],
            config,
        );
        let outcome = quorum.quote("BTC", "USD").await;
        assert_eq!(outcome.price, Some(BigDecimal::from_str("100").unwrap()));
        assert!(outcome.degraded.is_none());
    }
}

#[cfg(test)]
mod price_validation_tests {
    use super::*;
    use std::str::FromStr;

    fn feed() -> OraclePriceFeed {
        OraclePriceFeed::new(BigDecimal::from_str("100").unwrap(), "test")
    }

    #[test]
    fn rejects_nan_and_keeps_previous_price() {
        let mut f = feed();
        let err = f.update_from_raw("NaN", "test", Utc::now()).unwrap_err();
        assert!(matches!(err, OraclePriceError::NotFinite(_)));
        assert_eq!(f.current_price(), BigDecimal::from_str("100").unwrap());
    }

    #[test]
    fn rejects_positive_infinity_and_keeps_previous_price() {
        let mut f = feed();
        let err = f.update_from_raw("inf", "test", Utc::now()).unwrap_err();
        assert!(matches!(err, OraclePriceError::NotFinite(_)));
        assert_eq!(f.current_price(), BigDecimal::from_str("100").unwrap());
    }

    #[test]
    fn rejects_negative_infinity_and_keeps_previous_price() {
        let mut f = feed();
        let err = f.update_from_raw("-inf", "test", Utc::now()).unwrap_err();
        assert!(matches!(err, OraclePriceError::NotFinite(_)));
        assert_eq!(f.current_price(), BigDecimal::from_str("100").unwrap());
    }

    #[test]
    fn rejects_zero_and_keeps_previous_price() {
        let mut f = feed();
        let err = f.update_from_raw("0.0", "test", Utc::now()).unwrap_err();
        assert!(matches!(err, OraclePriceError::NotPositive(_)));
        assert_eq!(f.current_price(), BigDecimal::from_str("100").unwrap());
    }

    #[test]
    fn rejects_negative_and_keeps_previous_price() {
        let mut f = feed();
        let err = f.update_from_raw("-42.5", "test", Utc::now()).unwrap_err();
        assert!(matches!(err, OraclePriceError::NotPositive(_)));
        assert_eq!(f.current_price(), BigDecimal::from_str("100").unwrap());
    }

    #[test]
    fn accepts_valid_positive_price() {
        let mut f = feed();
        let now = Utc::now();
        let quote = f.update_from_raw("123.45", "primary", now).unwrap();
        assert_eq!(quote.price, BigDecimal::from_str("123.45").unwrap());
        assert_eq!(quote.source, "primary");
        assert_eq!(quote.quoted_at, now);
        assert_eq!(f.current_price(), BigDecimal::from_str("123.45").unwrap());
    }

    #[test]
    fn quote_carries_price_timestamp_and_source() {
        let initial = BigDecimal::from_str("50").unwrap();
        let f = OraclePriceFeed::new(initial.clone(), "static");
        let q = f.quote();
        assert_eq!(q.price, initial);
        assert_eq!(q.source, "static");
        // quoted_at is set at construction; just verify it is in the past or now
        assert!(q.quoted_at <= Utc::now());
    }

    #[test]
    fn current_price_delegates_to_quote() {
        let f = OraclePriceFeed::new(BigDecimal::from_str("77").unwrap(), "test");
        assert_eq!(f.current_price(), f.quote().price);
    }
}

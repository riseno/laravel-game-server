use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use laravel::container::Inject;
use laravel::time::ExactDuration;

use crate::Error;

/// The most labels a fleet, or a server with its fleet's, can have.
pub(crate) const MOST_LABELS: usize = 32;

/// A kind of match server, defined in code: its region, its labels, and how often its servers
/// send a heartbeat and how many in a row they may miss. [`Fleet::define`] starts one and
/// [`GameServerServiceProvider::fleet`](crate::GameServerServiceProvider::fleet) registers it. A
/// fleet's servers register with one of its [`FleetKey`](crate::FleetKey)s.
///
/// ```
/// use laravel::time::ToSpan;
/// use laravel_game_server::Fleet;
///
/// let ranked = Fleet::define("eu-ranked").region("eu").label("mode", "ranked");
/// let casual = Fleet::define("us-casual").region("us-east").heartbeat_every(2.seconds()).unhealthy_after(5);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct Fleet {
    pub(crate) name: String,
    pub(crate) region: Option<String>,
    pub(crate) labels: BTreeMap<String, String>,
    pub(crate) heartbeat_every: Duration,
    pub(crate) unhealthy_after: u32,
}

impl Fleet {
    /// The fleet `name`: 1 to 64 of `a-z`, `0-9`, `-`, `_` and `.`, as the fleet key command
    /// names it. It needs a [`region`](Self::region); it beats every 5 seconds and may miss 3, as
    /// Agones' servers, unless it says otherwise.
    ///
    /// ```
    /// let fleet = laravel_game_server::Fleet::define("eu-ranked").region("eu");
    /// ```
    pub fn define(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            region: None,
            labels: BTreeMap::new(),
            heartbeat_every: Duration::from_secs(5),
            unhealthy_after: 3,
        }
    }

    /// Where the fleet's servers run, such as `eu`: an allocation asks for a region. Required.
    ///
    /// ```
    /// let fleet = laravel_game_server::Fleet::define("eu-ranked").region("eu");
    /// ```
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// A label every server of the fleet has, such as its mode: an allocation that asks for it
    /// gets only servers that have it. A server can add labels of its own, but not change these.
    ///
    /// ```
    /// let fleet = laravel_game_server::Fleet::define("eu-ranked").region("eu").label("mode", "ranked");
    /// ```
    pub fn label(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.labels.insert(key.into(), value.into());
        self
    }

    /// How often the fleet's servers send a heartbeat: whole seconds, 1 to 60, 5 unless it's set.
    ///
    /// ```
    /// use laravel::time::ToSpan;
    ///
    /// let fleet = laravel_game_server::Fleet::define("eu-ranked").region("eu").heartbeat_every(2.seconds());
    /// ```
    pub fn heartbeat_every(mut self, period: impl Into<ExactDuration>) -> Self {
        self.heartbeat_every = *period.into();
        self
    }

    /// How many heartbeats in a row a server may miss before the sweeper takes it out: 1 to 10, 3
    /// unless it's set.
    ///
    /// ```
    /// let fleet = laravel_game_server::Fleet::define("eu-ranked").region("eu").unhealthy_after(5);
    /// ```
    pub const fn unhealthy_after(mut self, missed: u32) -> Self {
        self.unhealthy_after = missed;
        self
    }

    /// How long after its last heartbeat a server of the fleet is unhealthy.
    pub(crate) fn threshold(&self) -> Duration {
        self.heartbeat_every * self.unhealthy_after
    }

    /// The fleet's region; boot refused a fleet without one.
    pub(crate) fn region_name(&self) -> &str {
        self.region.as_deref().unwrap_or_default()
    }

    /// The error that names what to fix, if the definition can't work.
    fn check(&self) -> Result<(), Error> {
        let setting = format!("Fleet::define({:?})", self.name);
        if !is_name(&self.name) {
            return Err(Error::config(
                setting,
                "isn't a name a fleet can have: give 1 to 64 of a-z, 0-9, -, _ and ., such as \"eu-ranked\"",
            ));
        }
        match self.region.as_deref() {
            None => {
                return Err(Error::config(
                    setting,
                    "has no region: give it one with .region(\"eu\"), as allocations ask for a region",
                ));
            }
            Some(region) if !is_name(region) => {
                return Err(Error::config(
                    setting,
                    format!(
                        "has .region({region:?}): give 1 to 64 of a-z, 0-9, -, _ and ., such as \"eu\""
                    ),
                ));
            }
            Some(_) => {}
        }
        check_labels(&self.labels).map_err(|message| Error::config(&setting, message))?;
        let period = self.heartbeat_every;
        if period.subsec_nanos() != 0 || !(1..=60).contains(&period.as_secs()) {
            return Err(Error::config(
                &setting,
                format!(
                    "has .heartbeat_every({period:?}): give whole seconds, 1 to 60, such as 5.seconds()"
                ),
            ));
        }
        if !(1..=10).contains(&self.unhealthy_after) {
            return Err(Error::config(
                setting,
                format!(
                    "has .unhealthy_after({}): give 1 to 10 missed heartbeats, such as 3",
                    self.unhealthy_after
                ),
            ));
        }
        Ok(())
    }
}

/// Whether `name` is 1 to 64 of `a-z`, `0-9`, `-`, `_` and `.`: a fleet's or a region's.
pub(crate) fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
        })
}

/// What's wrong with `labels`, a fleet's or a server's, if anything: up to 32, each key 1 to 63 of
/// `a-z`, `0-9`, `-`, `_`, `.` and `/`, each value up to 63 characters with no control character.
pub(crate) fn check_labels(labels: &BTreeMap<String, String>) -> Result<(), String> {
    if labels.len() > MOST_LABELS {
        return Err(format!(
            "has {} labels: give {MOST_LABELS} at most",
            labels.len()
        ));
    }
    for (key, value) in labels {
        let keyed = !key.is_empty()
            && key.len() <= 63
            && key.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_./".contains(&byte)
            });
        if !keyed {
            return Err(format!(
                "has the label {key:?}: give a key of 1 to 63 of a-z, 0-9, -, _, . and /, such as \"mode\""
            ));
        }
        if value.chars().count() > 63 || value.contains(char::is_control) {
            return Err(format!(
                "has the label {key:?} with a value over 63 characters or with a control character: give a short value, such as \"ranked\""
            ));
        }
    }
    Ok(())
}

/// The registered fleets, by name: a container instance, so `laravel::resolve::<Fleets>()`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Fleets(HashMap<String, Arc<Fleet>>);

impl Fleets {
    pub(crate) fn new(fleets: &[Fleet]) -> Self {
        Self(
            fleets
                .iter()
                .map(|fleet| (fleet.name.clone(), Arc::new(fleet.clone())))
                .collect(),
        )
    }

    /// The registered fleets, or `Config` when the provider isn't registered.
    pub(crate) async fn current() -> laravel::Result<Inject<Self>> {
        laravel::resolve::<Self>().await.map_err(|_| {
            Error::config(
                "GameServerServiceProvider",
                "isn't registered: add it with providers.add(GameServerServiceProvider::new().fleet(Fleet::define(..).region(..)))",
            )
            .into()
        })
    }

    /// The fleet named `name`.
    pub(crate) fn get(&self, name: &str) -> Result<Arc<Fleet>, Error> {
        self.0
            .get(name)
            .cloned()
            .ok_or_else(|| Error::UnknownFleet {
                fleet: name.to_owned(),
            })
    }

    /// The fleet that sets the label `key`, the first by name if several do.
    pub(crate) fn setting(&self, key: &str) -> Option<&Fleet> {
        self.0
            .values()
            .filter(|fleet| fleet.labels.contains_key(key))
            .min_by(|a, b| a.name.cmp(&b.name))
            .map(AsRef::as_ref)
    }

    /// The error that names the fleet that can't work, if any: `fleets` are the provider's, in its
    /// order, as two of one name are one here.
    pub(crate) fn check(fleets: &[Fleet]) -> Result<(), Error> {
        for (i, fleet) in fleets.iter().enumerate() {
            fleet.check()?;
            if fleets[..i].iter().any(|before| before.name == fleet.name) {
                return Err(Error::config(
                    format!("Fleet::define({:?})", fleet.name),
                    "defines a fleet twice: give each fleet a name of its own",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use laravel::time::ToSpan;

    use super::*;

    fn refused(fleet: Fleet) -> String {
        Fleets::check(&[fleet]).unwrap_err().to_string()
    }

    #[test]
    fn a_fleet_beats_every_five_seconds_and_may_miss_three_unless_it_says_otherwise() {
        let fleet = Fleet::define("eu-ranked").region("eu");
        assert!(Fleets::check(std::slice::from_ref(&fleet)).is_ok());
        assert_eq!(fleet.threshold(), Duration::from_secs(15));
        let quick = fleet.heartbeat_every(2.seconds()).unhealthy_after(5);
        assert_eq!(quick.threshold(), Duration::from_secs(10));
    }

    #[test]
    fn boot_refuses_a_fleet_that_cant_work() {
        assert!(
            refused(Fleet::define("EU").region("eu")).contains("isn't a name a fleet can have")
        );
        assert!(refused(Fleet::define("eu-ranked")).contains("has no region"));
        assert!(refused(Fleet::define("eu-ranked").region("Europe West")).contains(".region("));
        assert!(
            refused(Fleet::define("eu").region("eu").label("Mode", "ranked"))
                .contains("has the label \"Mode\"")
        );
        assert!(
            refused(
                Fleet::define("eu")
                    .region("eu")
                    .label("mode", "x".repeat(64))
            )
            .contains("over 63 characters")
        );
        assert!(
            refused(Fleet::define("eu").region("eu").label("mode", "a\nb"))
                .contains("control character")
        );
        let many = (0..33).fold(Fleet::define("eu").region("eu"), |fleet, i| {
            fleet.label(format!("k{i}"), "v")
        });
        assert!(refused(many).contains("has 33 labels"));
        assert!(
            refused(
                Fleet::define("eu")
                    .region("eu")
                    .heartbeat_every(1_500.milliseconds())
            )
            .contains("give whole seconds, 1 to 60")
        );
        assert!(
            refused(
                Fleet::define("eu")
                    .region("eu")
                    .heartbeat_every(61.seconds())
            )
            .contains("1 to 60")
        );
        assert!(refused(Fleet::define("eu").region("eu").unhealthy_after(0)).contains("1 to 10"));
        assert_eq!(
            Fleets::check(&[
                Fleet::define("eu").region("eu"),
                Fleet::define("eu").region("us")
            ])
            .unwrap_err()
            .to_string(),
            "Fleet::define(\"eu\") defines a fleet twice: give each fleet a name of its own"
        );
    }
}

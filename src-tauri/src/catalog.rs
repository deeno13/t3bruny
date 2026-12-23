//! What a new machine can be made of. Bruny is asked once a day at most, restarts included.

use crate::bruny::{BrunyApiError, BrunyRestClient, Image, Plan, Region};
use crate::clock::SharedClock;
use crate::paths::AppPaths;
use crate::store::write_private;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::sync::Mutex;

const MAX_AGE: TimeDelta = TimeDelta::hours(24);

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub regions: Vec<Region>,
    pub plans: Vec<Plan>,
    pub images: Vec<Image>,
    pub fetched_at: DateTime<Utc>,
}

/// Software Bruny installs in a new machine as it first runs.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StarterPackage {
    /// None, whatever the dashboard has as the account's choice.
    Default,
    Laravel,
    Typescript,
    Java,
    Motion,
    Marketing,
}

impl StarterPackage {
    /// As `bruny create --starter` takes it.
    pub fn id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Laravel => "laravel",
            Self::Typescript => "typescript",
            Self::Java => "java",
            Self::Motion => "motion",
            Self::Marketing => "marketing",
        }
    }
}

pub struct CatalogCache {
    file: PathBuf,
    clock: SharedClock,
    /// Held while Bruny is asked, so that happens once at a time.
    cached: Mutex<Option<Catalog>>,
}

impl CatalogCache {
    pub fn new(paths: &AppPaths, clock: SharedClock) -> Self {
        Self {
            file: paths.catalog_file(),
            clock,
            cached: Mutex::default(),
        }
    }

    pub async fn get(&self, client: &BrunyRestClient) -> Result<Catalog, BrunyApiError> {
        let mut cached = self.cached.lock().await;
        if cached.is_none() {
            *cached = self.load();
        }
        if let Some(catalog) = cached.as_ref().filter(|c| self.is_fresh(c)) {
            return Ok(catalog.clone());
        }
        let (regions, plans, images) =
            tokio::try_join!(client.regions(), client.plans(), client.images())?;
        let catalog = Catalog {
            regions,
            plans,
            images,
            fetched_at: self.clock.now(),
        };
        if let Err(e) = self.save(&catalog) {
            tracing::warn!("could not save the catalog: {e:#}");
        }
        Ok(cached.insert(catalog).clone())
    }

    /// A clock set back must not keep a catalog for longer.
    fn is_fresh(&self, catalog: &Catalog) -> bool {
        let age = self.clock.now() - catalog.fetched_at;
        age >= TimeDelta::zero() && age < MAX_AGE
    }

    /// A missing or damaged file only means asking Bruny.
    fn load(&self) -> Option<Catalog> {
        serde_json::from_slice(&std::fs::read(&self.file).ok()?).ok()
    }

    fn save(&self, catalog: &Catalog) -> anyhow::Result<()> {
        write_private(&self.file, &serde_json::to_vec(catalog)?)
    }
}

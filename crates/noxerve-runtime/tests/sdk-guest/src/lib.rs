//! A guest of the host's tests built with the SDK: its exports are async,
//! and make their calls as a service does, through typed calls, spreads
//! and joins, which run at once. It waits on the test through `park`.

use std::time::Duration;

use noxerve::prelude::*;

#[noxerve::service]
struct Probe;

#[noxerve::service(wit = "test:sdk/probe@0.1.0")]
impl Probe {
    #[read_only]
    pub async fn wait(&self, tag: String) -> String {
        let released = test::calls::park::park(tag).await;
        format!("{}:{released}", noxerve::my_id())
    }

    #[read_only]
    pub async fn fail(&self) -> Result<String> {
        test::calls::park::park("gate".into()).await;
        bail!("failed on purpose")
    }

    #[read_only]
    pub async fn fan(&self, tags: Vec<String>) -> Result<Vec<String>> {
        tags.spread(|tag| self.wait(tag)).in_order().list().await
    }

    #[read_only]
    pub async fn first(&self, tags: Vec<String>) -> Result<String> {
        tags.spread(|tag| self.wait(tag)).first().await
    }

    #[read_only]
    pub async fn failfast(&self, tags: Vec<String>) -> Result<Vec<String>> {
        let waits = tags.spread(|tag| self.wait(tag)).in_order().list();
        let (_, waited) = join!(self.fail(), waits).await?;
        Ok(waited)
    }

    #[read_only]
    pub async fn ask(&self, key: Vec<u8>, tag: String) -> Result<String> {
        self.wait(tag).by_key(key).await
    }

    #[read_only]
    pub async fn within(&self, key: Vec<u8>, tag: String, shorten: u64) -> Result<String> {
        self.wait(tag)
            .by_key(key)
            .within(Duration::from_nanos(shorten))
            .await
    }

    #[read_only]
    pub async fn forever(&self, key: Vec<u8>, tag: String) -> Result<String> {
        self.wait(tag).by_key(key).within(Duration::MAX).await
    }

    #[read_only]
    pub fn inherited(&self) -> Option<u64> {
        test::calls::park::deadline()
    }

    #[read_only]
    pub async fn nests(&self, shorten: Option<u64>) -> Result<(Option<u64>, Option<u64>)> {
        let outer = test::calls::park::deadline();
        let inner = match shorten {
            Some(s) => self.inherited().within(Duration::from_nanos(s)).await?,
            None => self.inherited().await?,
        };
        Ok((outer, inner))
    }
}

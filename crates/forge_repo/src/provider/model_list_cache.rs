use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use forge_app::KVStore;
use forge_domain::{Model, ModelSource, Provider};
use forge_infra::CacacheStorage;
use tokio::task::{AbortHandle, JoinHandle};
use url::Url;

/// How long a caller that wants the current model list waits for the provider
/// before a remembered list is used instead.
const LIVE_TIMEOUT: Duration = Duration::from_secs(3);

/// How much longer that caller waits when no list is remembered, so that one
/// hanging provider does not block the models of the others.
const EXTRA_TIMEOUT: Duration = Duration::from_secs(12);

/// Remembers the model list of each provider on disk.
pub(super) struct ModelListCache {
    storage: Arc<CacacheStorage>,
    bg_refresh: BgRefresh,
}

impl ModelListCache {
    /// Creates a cache that keeps its entries in the given storage.
    pub fn new(storage: CacacheStorage) -> Self {
        Self { storage: Arc::new(storage), bg_refresh: BgRefresh::default() }
    }

    /// Returns the remembered list at once and refreshes it in the background.
    /// Waits for `fetch` only when nothing is remembered.
    ///
    /// # Errors
    /// Returns the error of `fetch` when nothing is remembered.
    pub async fn cached<Fut>(&self, key: String, fetch: Fut) -> anyhow::Result<Vec<Model>>
    where
        Fut: Future<Output = anyhow::Result<Vec<Model>>> + Send + 'static,
    {
        let cached = self.read(&key).await;
        let task = self.spawn_refresh(key, fetch);
        match cached {
            Some(models) => Ok(models),
            None => task.await?,
        }
    }

    /// Returns the list the provider serves now. The remembered list is used
    /// only when the provider does not answer within [`LIVE_TIMEOUT`]; without
    /// one, the call waits for up to [`EXTRA_TIMEOUT`] more.
    ///
    /// # Errors
    /// Returns the error of `fetch`, even when an older list is remembered, or
    /// an error when the provider does not answer in time.
    pub async fn latest<Fut>(&self, key: String, fetch: Fut) -> anyhow::Result<Vec<Model>>
    where
        Fut: Future<Output = anyhow::Result<Vec<Model>>> + Send + 'static,
    {
        let mut task = self.spawn_refresh(key.clone(), fetch);
        if let Ok(result) = tokio::time::timeout(LIVE_TIMEOUT, &mut task).await {
            return result?;
        }

        match self.read(&key).await {
            Some(models) => {
                tracing::warn!("Provider is slow to list its models; using the remembered list");
                Ok(models)
            }
            None => tokio::time::timeout(EXTRA_TIMEOUT, task)
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "The provider did not list its models within {} s",
                        (LIVE_TIMEOUT + EXTRA_TIMEOUT).as_secs()
                    )
                })??,
        }
    }

    /// Reads a remembered list. An empty list counts as missing: a server that
    /// was still starting must not hide its models later on.
    async fn read(&self, key: &String) -> Option<Vec<Model>> {
        self.storage
            .cache_get::<_, Vec<Model>>(key)
            .await
            .ok()
            .flatten()
            .filter(|models| !models.is_empty())
    }

    /// Fetches the list in a separate task that also remembers the result, so
    /// it is stored even when the caller stops waiting. The task is cancelled
    /// when the cache is dropped.
    fn spawn_refresh<Fut>(&self, key: String, fetch: Fut) -> JoinHandle<anyhow::Result<Vec<Model>>>
    where
        Fut: Future<Output = anyhow::Result<Vec<Model>>> + Send + 'static,
    {
        let storage = self.storage.clone();
        let task = tokio::spawn(async move {
            let result = fetch.await;
            match &result {
                Ok(models) => {
                    if let Err(err) = storage.cache_set(&key, models).await {
                        tracing::warn!(error = %err, "failed to cache model list");
                    }
                }
                Err(err) => tracing::warn!(error = %err, "failed to fetch models"),
            }
            result
        });
        self.bg_refresh.register(task.abort_handle());
        task
    }
}

/// Builds the cache key of a provider's model list. It includes the address, so
/// that a provider pointed at another server does not get the old server's
/// models.
pub(super) fn model_list_key(provider: &Provider<Url>) -> String {
    match provider.models() {
        Some(ModelSource::Url(url)) => format!("models:{}:{url}", provider.id.as_ref()),
        Some(ModelSource::Hardcoded(_)) | None => format!("models:{}", provider.id.as_ref()),
    }
}

/// Tracks abort handles for background tasks and cancels them on drop.
#[derive(Default)]
struct BgRefresh(std::sync::Mutex<Vec<AbortHandle>>);

impl BgRefresh {
    /// Registers an abort handle to be cancelled when this guard is dropped.
    fn register(&self, handle: AbortHandle) {
        if let Ok(mut handles) = self.0.lock() {
            handles.retain(|handle| !handle.is_finished());
            handles.push(handle);
        }
    }
}

impl Drop for BgRefresh {
    fn drop(&mut self) {
        if let Ok(mut handles) = self.0.lock() {
            for handle in handles.drain(..) {
                handle.abort();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use forge_domain::{ProviderId, ProviderResponse, ProviderType};
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;

    use super::*;

    const KEY: &str = "models:vllm";

    async fn fixture(remembered: Option<Vec<Model>>) -> (TempDir, ModelListCache) {
        let dir = tempfile::tempdir().unwrap();
        let storage = CacacheStorage::new(dir.path().to_path_buf(), None);
        if let Some(models) = remembered {
            storage.cache_set(&KEY.to_string(), &models).await.unwrap();
        }
        (dir, ModelListCache::new(storage))
    }

    fn models(id: &str) -> Vec<Model> {
        vec![Model::new(id)]
    }

    fn provider(models: ModelSource<Url>) -> Provider<Url> {
        Provider {
            id: ProviderId::from("vllm".to_string()),
            provider_type: ProviderType::Llm,
            response: Some(ProviderResponse::OpenAI),
            url: Url::parse("http://localhost:8000/v1/chat/completions").unwrap(),
            models: Some(models),
            auth_methods: vec![],
            url_params: vec![],
            credential: None,
            custom_headers: None,
        }
    }

    #[tokio::test]
    async fn test_latest_ignores_remembered_list_when_provider_answers() {
        let (_dir, cache) = fixture(Some(models("old"))).await;

        let actual = cache
            .latest(KEY.to_string(), async { Ok(models("new")) })
            .await
            .unwrap();

        let expected = models("new");
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn test_latest_remembers_the_answer() {
        let (_dir, cache) = fixture(Some(models("old"))).await;
        cache
            .latest(KEY.to_string(), async { Ok(models("new")) })
            .await
            .unwrap();

        let actual = cache.read(&KEY.to_string()).await;

        let expected = Some(models("new"));
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn test_latest_reports_error_instead_of_remembered_list() {
        let (_dir, cache) = fixture(Some(models("old"))).await;

        let actual = cache
            .latest(KEY.to_string(), async { Err(anyhow::anyhow!("503")) })
            .await
            .unwrap_err()
            .to_string();

        let expected = "503";
        assert_eq!(actual, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn test_latest_uses_remembered_list_when_provider_hangs() {
        let (_dir, cache) = fixture(Some(models("old"))).await;

        let actual = cache
            .latest(KEY.to_string(), std::future::pending())
            .await
            .unwrap();

        let expected = models("old");
        assert_eq!(actual, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn test_latest_waits_for_slow_provider_when_nothing_is_remembered() {
        let (_dir, cache) = fixture(None).await;

        let actual = cache
            .latest(KEY.to_string(), async {
                tokio::time::sleep(LIVE_TIMEOUT + Duration::from_millis(200)).await;
                Ok(models("new"))
            })
            .await
            .unwrap();

        let expected = models("new");
        assert_eq!(actual, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn test_latest_gives_up_on_hanging_provider_when_nothing_is_remembered() {
        let (_dir, cache) = fixture(None).await;

        let actual = cache
            .latest(KEY.to_string(), std::future::pending())
            .await
            .unwrap_err()
            .to_string();

        let expected = "The provider did not list its models within 15 s";
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn test_cached_returns_remembered_list_without_waiting() {
        let (_dir, cache) = fixture(Some(models("old"))).await;

        let actual = cache
            .cached(KEY.to_string(), std::future::pending())
            .await
            .unwrap();

        let expected = models("old");
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn test_cached_does_not_trust_remembered_empty_list() {
        let (_dir, cache) = fixture(Some(vec![])).await;

        let actual = cache
            .cached(KEY.to_string(), async { Ok(models("new")) })
            .await
            .unwrap();

        let expected = models("new");
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_key_differs_between_addresses_of_one_provider() {
        let fixture = [
            "http://localhost:8000/v1/models",
            "http://localhost:8888/v1/models",
        ];

        let actual = fixture
            .map(|url| model_list_key(&provider(ModelSource::Url(Url::parse(url).unwrap()))));

        let expected = [
            "models:vllm:http://localhost:8000/v1/models".to_string(),
            "models:vllm:http://localhost:8888/v1/models".to_string(),
        ];
        assert_eq!(actual, expected);
    }
}

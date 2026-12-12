use crate::cache::common::{Cache, count_cache_insert, count_cache_outcome, eviction_listener};
use crate::cache::{Cached, ControlPlaneResult, CplaneExpiry};
use crate::config::CacheOptions;
use crate::control_plane::NodeInfo;
use crate::intern::{EndpointIdInt, ProjectIdInt};
use crate::metrics::{CacheKind, Metrics};
use crate::types::{EndpointCacheKey, EndpointId};

pub(crate) struct NodeInfoCache(moka::sync::Cache<EndpointCacheKey, ControlPlaneResult<NodeInfo>>);
pub(crate) type CachedNodeInfo = Cached<&'static NodeInfoCache, NodeInfo>;

impl Cache for NodeInfoCache {
    type Key = EndpointCacheKey;
    type Value = ControlPlaneResult<NodeInfo>;

    fn invalidate(&self, info: &EndpointCacheKey) {
        self.0.invalidate(info);
    }
}

impl NodeInfoCache {
    pub fn new(config: CacheOptions) -> Self {
        let builder = moka::sync::Cache::builder()
            .name("node_info")
            .expire_after(CplaneExpiry::default());
        let builder = config.moka(builder);

        if let Some(size) = config.size {
            Metrics::get()
                .cache
                .capacity
                .set(CacheKind::NodeInfo, size as i64);
        }

        let builder = builder
            .eviction_listener(|_k, _v, cause| eviction_listener(CacheKind::NodeInfo, cause));

        Self(builder.build())
    }

    pub fn insert(&self, key: EndpointCacheKey, value: ControlPlaneResult<NodeInfo>) {
        count_cache_insert(CacheKind::NodeInfo);
        self.0.insert(key, value);
    }

    /// Drops the cached answers for these endpoints, whatever options they
    /// were woken with, so the next connection calls `wake_compute` again.
    /// The control plane sends this when a compute stops or moves before
    /// its cached address would expire, for example when it suspends a
    /// project or restarts a compute; the cached address would otherwise
    /// cost each new connection the connect timeout.
    pub(crate) fn invalidate_endpoints(&self, ids: &[EndpointIdInt]) {
        self.invalidate_matching(|key, value| match value {
            Ok(node) => ids.contains(&node.aux.endpoint_id),
            // Cached errors carry no endpoint: match the key, whose first
            // word is the endpoint name the client gave (pooler or not).
            Err(_) => {
                let name = key.split(' ').next().unwrap_or_default();
                let id = EndpointId::from(name).normalize();
                ids.iter().any(|ep| ep.as_str() == &*id)
            }
        });
    }

    /// Drops the cached answers for the endpoints of these projects. Cached
    /// errors name no project and expire on their own.
    pub(crate) fn invalidate_projects(&self, ids: &[ProjectIdInt]) {
        self.invalidate_matching(
            |_, value| matches!(value, Ok(node) if ids.contains(&node.aux.project_id)),
        );
    }

    fn invalidate_matching(
        &self,
        matches: impl Fn(&EndpointCacheKey, &ControlPlaneResult<NodeInfo>) -> bool,
    ) {
        let keys: Vec<_> = self
            .0
            .iter()
            .filter(|(key, value)| matches(key, value))
            .map(|(key, _)| key)
            .collect();
        for key in keys {
            self.0.invalidate(&*key);
        }
    }

    pub fn get(&self, key: &EndpointCacheKey) -> Option<ControlPlaneResult<NodeInfo>> {
        count_cache_outcome(CacheKind::NodeInfo, self.0.get(key))
    }

    pub fn get_entry(
        &'static self,
        key: &EndpointCacheKey,
    ) -> Option<ControlPlaneResult<CachedNodeInfo>> {
        self.get(key).map(|res| {
            res.map(|value| Cached {
                token: Some((self, key.clone())),
                value,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use postgres_client::config::SslMode;

    use super::*;
    use crate::compute::ConnectInfo;
    use crate::control_plane::messages::{ColdStartInfo, ControlPlaneErrorMessage, MetricsAuxInfo};
    use crate::types::{BranchId, ProjectId};

    fn node(endpoint: &str, project: &str) -> NodeInfo {
        NodeInfo {
            conn_info: ConnectInfo {
                host: "compute".into(),
                port: 5432,
                ssl_mode: SslMode::Disable,
                host_addr: None,
            },
            aux: MetricsAuxInfo {
                endpoint_id: (&EndpointId::from(endpoint)).into(),
                project_id: (&ProjectId::from(project)).into(),
                branch_id: (&BranchId::from("branch")).into(),
                compute_id: "compute".into(),
                cold_start_info: ColdStartInfo::Warm,
            },
        }
    }

    fn cache() -> NodeInfoCache {
        NodeInfoCache::new(CacheOptions {
            size: Some(100),
            absolute_ttl: None,
            idle_ttl: None,
        })
    }

    fn present(cache: &NodeInfoCache, key: &str) -> bool {
        cache.0.run_pending_tasks();
        cache.0.contains_key(&EndpointCacheKey::from(key))
    }

    #[test]
    fn invalidate_endpoints() {
        let cache = cache();
        cache.insert("ep-a".into(), Ok(node("ep-a", "p1")));
        cache.insert("ep-a-pooler lsn:0/1".into(), Ok(node("ep-a", "p1")));
        cache.insert("ep-b".into(), Ok(node("ep-b", "p1")));
        let err = Box::new(ControlPlaneErrorMessage {
            error: "compute is not available".into(),
            http_status_code: http::StatusCode::LOCKED,
            status: None,
        });
        cache.insert("ep-a-pooler".into(), Err(err.clone()));
        cache.insert("ep-c".into(), Err(err));

        cache.invalidate_endpoints(&[(&EndpointId::from("ep-a")).into()]);
        for key in ["ep-a", "ep-a-pooler lsn:0/1", "ep-a-pooler"] {
            assert!(!present(&cache, key), "{key} kept");
        }
        for key in ["ep-b", "ep-c"] {
            assert!(present(&cache, key), "{key} dropped");
        }
    }

    #[test]
    fn invalidate_projects() {
        let cache = cache();
        cache.insert("ep-a".into(), Ok(node("ep-a", "p1")));
        cache.insert("ep-b-pooler".into(), Ok(node("ep-b", "p1")));
        cache.insert("ep-c".into(), Ok(node("ep-c", "p2")));

        cache.invalidate_projects(&[(&ProjectId::from("p1")).into()]);
        assert!(!present(&cache, "ep-a"));
        assert!(!present(&cache, "ep-b-pooler"));
        assert!(present(&cache, "ep-c"));
    }
}

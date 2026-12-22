use super::{
    CacheDecision, CacheEntry, CookieRequest, FrameId, Headers, InteractionError,
    InteractiveBrowser, KernelError, NetworkPartitionKey, PartitionIsolationReceipt, Url,
    parse_set_cookie,
};

impl InteractiveBrowser {
    /// Proves that two frames' JavaScript realms do not share `window` globals:
    /// a marker installed in each realm is `undefined` in the other.
    ///
    /// # Errors
    /// Returns [`InteractionError`] when either frame is unknown or evaluation
    /// throws.
    pub fn verify_realm_isolation(
        &mut self,
        root_frame: FrameId,
        child_frame: FrameId,
    ) -> Result<bool, InteractionError> {
        let _ = self.evaluate_child(root_frame, "window.__rootSecret = 'alpha-only'")?;
        let _ = self.evaluate_child(child_frame, "window.__childSecret = 'partner-only'")?;
        let child_sees_root = self.evaluate_child(child_frame, "typeof window.__rootSecret")?;
        let root_sees_child = self.evaluate_child(root_frame, "typeof window.__childSecret")?;
        Ok(child_sees_root == "undefined" && root_sees_child == "undefined")
    }

    /// Exercises and verifies top-level site cookie jar and double-keyed HTTP
    /// cache isolation between `root_url` and `cross_site_url`.
    ///
    /// # Errors
    /// Returns [`InteractionError`] if URLs cannot form network partition keys.
    pub fn verify_partition_isolation(
        &mut self,
        cross_site_url: &str,
    ) -> Result<PartitionIsolationReceipt, InteractionError> {
        let root_url_str = self.frame_ref(self.root_frame())?.url.clone();
        let root_url =
            Url::parse(&root_url_str).map_err(|err| InteractionError::Kernel(err.into()))?;
        let cross_url =
            Url::parse(cross_site_url).map_err(|err| InteractionError::Kernel(err.into()))?;
        let pid = self.kernel.partition_id();

        let root_net = NetworkPartitionKey::from_urls(pid, &root_url, &root_url)
            .ok_or_else(|| InteractionError::InvalidState("root URL lacks site key".into()))?;
        let embedded_cross_net = NetworkPartitionKey::from_urls(pid, &root_url, &cross_url)
            .ok_or_else(|| InteractionError::InvalidState("child URL lacks site key".into()))?;
        let top_cross_net = NetworkPartitionKey::from_urls(pid, &cross_url, &cross_url)
            .ok_or_else(|| InteractionError::InvalidState("cross URL lacks site key".into()))?;

        let (root_site_cookies, cross_site_visible_root_cookies, cross_jar_write_rejected) =
            self.verify_cookie_jars(&root_url, &cross_url, &root_net, &top_cross_net)?;
        let cache_double_keyed =
            self.verify_double_keyed_cache(&root_url, &root_net, &embedded_cross_net)?;

        Ok(PartitionIsolationReceipt {
            root_site_cookies,
            cross_site_visible_root_cookies,
            cross_jar_write_rejected,
            cache_double_keyed,
        })
    }

    fn verify_cookie_jars(
        &mut self,
        root_url: &Url,
        cross_url: &Url,
        root_net: &NetworkPartitionKey,
        top_cross_net: &NetworkPartitionKey,
    ) -> Result<(usize, usize, bool), InteractionError> {
        let root_host = root_url.hostname();
        let root_host_str = if root_host.is_empty() {
            "example.com"
        } else {
            root_host.as_str()
        };
        let cookie = parse_set_cookie(
            "session=root-secret",
            root_host_str,
            "/",
            true,
            1_700_000_000,
        )
        .map_err(|err| InteractionError::InvalidState(err.to_string()))?;
        self.kernel
            .partitions()
            .partition_mut(root_net)
            .store_cookie(root_net, cookie, 1_700_000_000, true)
            .map_err(KernelError::from)?;

        let foreign_host = cross_url.hostname();
        let foreign_host_str = if foreign_host.is_empty() {
            "other.test"
        } else {
            foreign_host.as_str()
        };
        let foreign_cookie = parse_set_cookie(
            "session=foreign",
            foreign_host_str,
            "/",
            true,
            1_700_000_000,
        )
        .map_err(|err| InteractionError::InvalidState(err.to_string()))?;
        let rejected = self
            .kernel
            .partitions()
            .partition_mut(root_net)
            .store_cookie(top_cross_net, foreign_cookie, 1_700_000_000, true)
            .is_err();

        let req = CookieRequest {
            host: root_host_str,
            path: "/",
            secure_scheme: true,
            same_site_for_cookies: true,
            is_top_level_navigation: true,
            safe_method: true,
            partition: None,
            has_storage_access: false,
            now_unix: 1_700_000_001,
        };
        let root_count = self
            .kernel
            .partitions()
            .partition_mut(root_net)
            .cookies_for(root_net, &req)
            .map_err(KernelError::from)?
            .len();
        let cross_count = self
            .kernel
            .partitions()
            .partition_mut(top_cross_net)
            .cookies_for(top_cross_net, &req)
            .map_err(KernelError::from)?
            .len();
        Ok((root_count, cross_count, rejected))
    }

    fn verify_double_keyed_cache(
        &mut self,
        root_url: &Url,
        root_net: &NetworkPartitionKey,
        embedded_cross_net: &NetworkPartitionKey,
    ) -> Result<bool, InteractionError> {
        let resource_uri = format!("{}shared.js", root_url.href());
        let cache_entry = CacheEntry {
            status: 200,
            headers: Headers::new(),
            body: b"console.log('cached');".to_vec(),
            stored_at_unix: 1_700_000_000,
            freshness_lifetime_secs: 3600,
            method: "GET".to_owned(),
            uri: resource_uri.clone(),
            vary_key: Vec::new(),
            date_unix: Some(1_700_000_000),
            age_secs: 0,
        };
        self.kernel
            .partitions()
            .partition_mut(root_net)
            .store_response(root_net, cache_entry)
            .map_err(KernelError::from)?;

        let headers = Headers::new();
        let (root_hit, _) = self
            .kernel
            .partitions()
            .partition_mut(root_net)
            .lookup(root_net, "GET", &resource_uri, &headers, 1_700_000_001)
            .map_err(KernelError::from)?;
        let (subframe_miss, _) = self
            .kernel
            .partitions()
            .partition_mut(root_net)
            .lookup(
                embedded_cross_net,
                "GET",
                &resource_uri,
                &headers,
                1_700_000_001,
            )
            .map_err(KernelError::from)?;
        Ok(root_hit == CacheDecision::Fresh && subframe_miss == CacheDecision::Miss)
    }
}

#[derive(Debug, Clone)]
pub struct RouteEntry<T> {
    pub path_prefix: String,
    pub value: T,
}

#[derive(Debug, Clone)]
pub struct Router<T> {
    routes: Vec<RouteEntry<T>>,
}

#[derive(Debug, Clone, Copy)]
pub struct MatchedRoute<'a, T> {
    pub path_prefix: &'a str,
    pub value: &'a T,
}

impl<T> Router<T> {
    pub fn new(routes: Vec<RouteEntry<T>>) -> Self {
        let mut routes = routes
            .into_iter()
            .map(|entry| RouteEntry {
                path_prefix: normalize_prefix(&entry.path_prefix),
                value: entry.value,
            })
            .collect::<Vec<_>>();

        routes.sort_by(|a, b| b.path_prefix.len().cmp(&a.path_prefix.len()));

        Self { routes }
    }

    pub fn find(&self, path: &str) -> Option<MatchedRoute<'_, T>> {
        self.routes.iter().find_map(|entry| {
            if prefix_matches(path, &entry.path_prefix) {
                Some(MatchedRoute {
                    path_prefix: &entry.path_prefix,
                    value: &entry.value,
                })
            } else {
                None
            }
        })
    }

    pub fn len(&self) -> usize {
        self.routes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }
}

fn normalize_prefix(prefix: &str) -> String {
    if prefix == "/" {
        return "/".to_string();
    }

    let trimmed = prefix.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn prefix_matches(path: &str, prefix: &str) -> bool {
    if prefix == "/" {
        return true;
    }

    if path == prefix {
        return true;
    }

    if !path.starts_with(prefix) {
        return false;
    }

    path.as_bytes()
        .get(prefix.len())
        .is_some_and(|next| *next == b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_longest_prefix() {
        let router = Router::new(vec![
            RouteEntry {
                path_prefix: "/api".to_string(),
                value: "api",
            },
            RouteEntry {
                path_prefix: "/api/v1".to_string(),
                value: "v1",
            },
            RouteEntry {
                path_prefix: "/".to_string(),
                value: "root",
            },
        ]);

        let matched = router.find("/api/v1/users").expect("should match");
        assert_eq!(matched.value, &"v1");
    }

    #[test]
    fn does_not_match_partial_segment() {
        let router = Router::new(vec![RouteEntry {
            path_prefix: "/api".to_string(),
            value: "api",
        }]);

        assert!(router.find("/api2").is_none());
        assert!(router.find("/api/users").is_some());
    }

    #[test]
    fn normalizes_trailing_slash() {
        let router = Router::new(vec![RouteEntry {
            path_prefix: "/api/".to_string(),
            value: "api",
        }]);

        assert!(router.find("/api").is_some());
        assert!(router.find("/api/users").is_some());
    }
}

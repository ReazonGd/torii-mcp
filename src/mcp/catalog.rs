use std::collections::BTreeMap;
use std::sync::Arc;

use regex::Regex;
use rmcp::model::{Prompt, Resource, ResourceTemplate, Tool};

use crate::config::{CollisionPolicy, UpstreamConfig};

use super::error::{ProxyError, Result};
use super::names;

#[doc = "Routing information for one exposed tool."]
#[derive(Debug, Clone)]
pub struct ToolRoute {
    #[doc = "Upstream identifier that owns the tool."]
    pub upstream_id: String,
    #[doc = "Original tool name on the upstream server."]
    pub original_name: String,
    #[doc = "Exposed tool definition returned to downstream clients."]
    pub tool: Tool,
}

#[doc = "Routing information for one exposed prompt."]
#[derive(Debug, Clone)]
pub struct PromptRoute {
    #[doc = "Upstream identifier that owns the prompt."]
    pub upstream_id: String,
    #[doc = "Original prompt name on the upstream server."]
    pub original_name: String,
    #[doc = "Exposed prompt definition returned to downstream clients."]
    pub prompt: Prompt,
}

#[doc = "Routing information for one exposed resource."]
#[derive(Debug, Clone)]
pub struct ResourceRoute {
    #[doc = "Upstream identifier that owns the resource."]
    pub upstream_id: String,
    #[doc = "Original resource URI on the upstream server."]
    pub original_uri: String,
    #[doc = "Exposed resource definition returned to downstream clients."]
    pub resource: Resource,
}

#[doc = "Routing information for one exposed resource template."]
#[derive(Debug, Clone)]
pub struct ResourceTemplateRoute {
    #[doc = "Upstream identifier that owns the resource template."]
    pub upstream_id: String,
    #[doc = "Original resource template URI on the upstream server."]
    pub original_uri_template: String,
    #[doc = "Exposed resource template definition returned to downstream clients."]
    pub template: ResourceTemplate,
    matcher: Option<Regex>,
}

#[doc = "Aggregated catalog for one downstream session."]
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    tools: BTreeMap<String, ToolRoute>,
    prompts: BTreeMap<String, PromptRoute>,
    resources: BTreeMap<String, ResourceRoute>,
    resource_templates: BTreeMap<String, ResourceTemplateRoute>,
    upstream_tool_counts: BTreeMap<String, usize>,
}

impl Catalog {
    #[doc = "Create an empty catalog."]
    pub fn new() -> Self {
        Self::default()
    }

    #[doc = "Return the exposed tools in deterministic order."]
    pub fn list_tools(&self) -> Vec<Tool> {
        self.tools
            .values()
            .map(|route| route.tool.clone())
            .collect()
    }

    #[doc = "Search exposed tools by query and optional upstream identifier."]
    pub fn search_tools(
        &self,
        query: Option<&str>,
        upstream: Option<&str>,
        limit: usize,
    ) -> Vec<(&str, &ToolRoute)> {
        let needle = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);
        let upstream_filter = upstream.map(str::trim).filter(|u| !u.is_empty());

        self.tools
            .iter()
            .filter(|(exposed, route)| {
                if let Some(target_upstream) = upstream_filter
                    && route.upstream_id != target_upstream
                {
                    return false;
                }
                let Some(ref q) = needle else {
                    return true;
                };
                if exposed.to_lowercase().contains(q)
                    || route.original_name.to_lowercase().contains(q)
                    || route.upstream_id.to_lowercase().contains(q)
                {
                    return true;
                }
                route
                    .tool
                    .description
                    .as_deref()
                    .is_some_and(|desc| desc.to_lowercase().contains(q))
            })
            .take(limit)
            .map(|(exposed, route)| (exposed.as_str(), route))
            .collect()
    }

    #[doc = "Return a tool route by exposed name."]
    pub fn get_tool(&self, name: &str) -> Option<&ToolRoute> {
        self.tools.get(name)
    }

    #[doc = "Return the count of exposed tools per upstream."]
    pub fn upstream_tool_counts(&self) -> &BTreeMap<String, usize> {
        &self.upstream_tool_counts
    }

    #[doc = "Return the exposed prompts in deterministic order."]
    pub fn list_prompts(&self) -> Vec<Prompt> {
        self.prompts
            .values()
            .map(|route| route.prompt.clone())
            .collect()
    }

    #[doc = "Return a prompt route by exposed name."]
    pub fn get_prompt(&self, name: &str) -> Option<&PromptRoute> {
        self.prompts.get(name)
    }

    #[doc = "Return the exposed resources in deterministic order."]
    pub fn list_resources(&self) -> Vec<Resource> {
        self.resources
            .values()
            .map(|route| route.resource.clone())
            .collect()
    }

    #[doc = "Return a resource route by exposed URI."]
    pub fn get_resource(&self, uri: &str) -> Option<&ResourceRoute> {
        self.resources.get(uri)
    }

    #[doc = "Return the exposed resource templates in deterministic order."]
    pub fn list_resource_templates(&self) -> Vec<ResourceTemplate> {
        self.resource_templates
            .values()
            .map(|route| route.template.clone())
            .collect()
    }

    #[doc = "Return a resource template route by exposed URI template."]
    pub fn get_resource_template(&self, uri_template: &str) -> Option<&ResourceTemplateRoute> {
        self.resource_templates.get(uri_template)
    }

    #[doc = "Find the first resource template route whose URI template matches a concrete URI."]
    pub fn match_resource_template(&self, uri: &str) -> Option<&ResourceTemplateRoute> {
        self.resource_templates.values().find(|route| {
            route
                .matcher
                .as_ref()
                .is_some_and(|regex| regex.is_match(uri))
        })
    }

    #[doc = "Return tool routes in deterministic order."]
    pub fn tool_routes(&self) -> impl Iterator<Item = &ToolRoute> {
        self.tools.values()
    }

    #[doc = "Return prompt routes in deterministic order."]
    pub fn prompt_routes(&self) -> impl Iterator<Item = &PromptRoute> {
        self.prompts.values()
    }

    #[doc = "Return resource routes in deterministic order."]
    pub fn resource_routes(&self) -> impl Iterator<Item = &ResourceRoute> {
        self.resources.values()
    }

    #[doc = "Return resource template routes in deterministic order."]
    pub fn resource_template_routes(&self) -> impl Iterator<Item = &ResourceTemplateRoute> {
        self.resource_templates.values()
    }

    #[doc = "Remove every route contributed by an upstream."]
    pub fn remove_upstream(&mut self, upstream_id: &str) {
        self.tools
            .retain(|_, route| route.upstream_id != upstream_id);
        self.prompts
            .retain(|_, route| route.upstream_id != upstream_id);
        self.resources
            .retain(|_, route| route.upstream_id != upstream_id);
        self.resource_templates
            .retain(|_, route| route.upstream_id != upstream_id);
        self.upstream_tool_counts.remove(upstream_id);
    }

    #[doc = "Return whether the catalog contains any route for an upstream."]
    pub fn has_upstream(&self, upstream_id: &str) -> bool {
        self.upstream_tool_counts.contains_key(upstream_id)
            || self
                .tools
                .values()
                .any(|route| route.upstream_id == upstream_id)
            || self
                .prompts
                .values()
                .any(|route| route.upstream_id == upstream_id)
            || self
                .resources
                .values()
                .any(|route| route.upstream_id == upstream_id)
            || self
                .resource_templates
                .values()
                .any(|route| route.upstream_id == upstream_id)
    }

    #[doc = "Clone routes owned by an upstream into another catalog."]
    pub fn copy_upstream_from(&mut self, source: &Catalog, upstream_id: &str) {
        for (name, route) in &source.tools {
            if route.upstream_id == upstream_id {
                self.tools.insert(name.clone(), route.clone());
            }
        }
        for (name, route) in &source.prompts {
            if route.upstream_id == upstream_id {
                self.prompts.insert(name.clone(), route.clone());
            }
        }
        for (name, route) in &source.resources {
            if route.upstream_id == upstream_id {
                self.resources.insert(name.clone(), route.clone());
            }
        }
        for (name, route) in &source.resource_templates {
            if route.upstream_id == upstream_id {
                self.resource_templates.insert(name.clone(), route.clone());
            }
        }
        if let Some(count) = source.upstream_tool_counts.get(upstream_id) {
            self.upstream_tool_counts
                .insert(upstream_id.to_string(), *count);
        }
    }

    #[doc = "Insert a tool route, applying the configured collision policy."]
    pub fn insert_tool(
        &mut self,
        upstream_id: &str,
        upstream: &UpstreamConfig,
        original: Tool,
    ) -> Result<()> {
        let original_name = original.name.to_string();
        let exposed_name = names::expose(upstream_id, upstream, &original_name)?;

        if let Some(existing) = self.tools.get(&exposed_name) {
            return handle_collision(
                &upstream.on_collision,
                exposed_name,
                existing.upstream_id.clone(),
                upstream_id.to_string(),
            );
        }

        let mut tool = original;
        tool.name = exposed_name.clone().into();
        self.tools.insert(
            exposed_name,
            ToolRoute {
                upstream_id: upstream_id.to_string(),
                original_name,
                tool,
            },
        );
        *self
            .upstream_tool_counts
            .entry(upstream_id.to_string())
            .or_insert(0) += 1;
        Ok(())
    }

    #[doc = "Insert a prompt route, applying the configured collision policy."]
    pub fn insert_prompt(
        &mut self,
        upstream_id: &str,
        upstream: &UpstreamConfig,
        original: Prompt,
    ) -> Result<()> {
        let original_name = original.name.clone();
        let exposed_name = names::expose(upstream_id, upstream, &original_name)?;

        if let Some(existing) = self.prompts.get(&exposed_name) {
            return handle_collision(
                &upstream.on_collision,
                exposed_name,
                existing.upstream_id.clone(),
                upstream_id.to_string(),
            );
        }

        let mut prompt = original;
        prompt.name = exposed_name.clone();
        self.prompts.insert(
            exposed_name,
            PromptRoute {
                upstream_id: upstream_id.to_string(),
                original_name,
                prompt,
            },
        );
        Ok(())
    }

    #[doc = "Insert a resource route, applying the configured collision policy."]
    pub fn insert_resource(
        &mut self,
        upstream_id: &str,
        upstream: &UpstreamConfig,
        original: Resource,
    ) -> Result<()> {
        let uri = original.uri.clone();
        if let Some(existing) = self.resources.get(&uri) {
            return handle_collision(
                &upstream.on_collision,
                uri,
                existing.upstream_id.clone(),
                upstream_id.to_string(),
            );
        }

        self.resources.insert(
            uri.clone(),
            ResourceRoute {
                upstream_id: upstream_id.to_string(),
                original_uri: uri,
                resource: original,
            },
        );
        Ok(())
    }

    #[doc = "Insert a resource template route, applying the configured collision policy."]
    pub fn insert_resource_template(
        &mut self,
        upstream_id: &str,
        upstream: &UpstreamConfig,
        original: ResourceTemplate,
    ) -> Result<()> {
        let uri_template = original.uri_template.clone();
        if let Some(existing) = self.resource_templates.get(&uri_template) {
            return handle_collision(
                &upstream.on_collision,
                uri_template,
                existing.upstream_id.clone(),
                upstream_id.to_string(),
            );
        }

        let matcher = compile_uri_template(&uri_template);
        self.resource_templates.insert(
            uri_template.clone(),
            ResourceTemplateRoute {
                upstream_id: upstream_id.to_string(),
                original_uri_template: uri_template,
                template: original,
                matcher,
            },
        );
        Ok(())
    }
}

fn compile_uri_template(template: &str) -> Option<Regex> {
    let mut pattern = String::from("^");
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        pattern.push_str(&regex::escape(&rest[..start]));
        let after = &rest[start + 1..];
        let end = after.find('}')?;
        let expr = &after[..end];
        if expr.starts_with('+') || expr.starts_with('#') {
            pattern.push_str(".+");
        } else if expr.starts_with('/') {
            pattern.push_str("(?:/[^/?#]+)*");
        } else if expr.starts_with('?') || expr.starts_with('&') {
            pattern.push_str("(?:[?&][^#]*)?");
        } else {
            pattern.push_str("[^/?#]+");
        }
        rest = &after[end + 1..];
    }
    pattern.push_str(&regex::escape(rest));
    pattern.push('$');
    Regex::new(&pattern).ok()
}

fn handle_collision(
    policy: &CollisionPolicy,
    name: String,
    existing: String,
    incoming: String,
) -> Result<()> {
    match policy {
        CollisionPolicy::Error => Err(ProxyError::NameCollision {
            name,
            existing,
            incoming,
        }),
        CollisionPolicy::FirstWins | CollisionPolicy::Skip => Ok(()),
    }
}

#[doc = "Shared catalog snapshot."]
pub type SharedCatalog = Arc<Catalog>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CollisionPolicy, UpstreamConfig};
    use rmcp::model::Tool;
    use std::sync::Arc;

    fn tool(name: &str) -> Tool {
        Tool::new(name.to_string(), "test", Arc::new(serde_json::Map::new()))
    }

    #[test]
    fn inserts_and_routes_tool() {
        let mut catalog = Catalog::new();
        let config = UpstreamConfig::default();
        catalog
            .insert_tool("alpha", &config, tool("search"))
            .expect("insert");
        let route = catalog.get_tool("alpha__search").expect("route");
        assert_eq!(route.upstream_id, "alpha");
        assert_eq!(route.original_name, "search");
        assert_eq!(catalog.list_tools().len(), 1);
        assert_eq!(catalog.upstream_tool_counts().get("alpha"), Some(&1));
    }

    #[test]
    fn collision_error() {
        let mut catalog = Catalog::new();
        let config = UpstreamConfig {
            tool_prefix: Some("shared".to_string()),
            ..UpstreamConfig::default()
        };
        catalog
            .insert_tool("alpha", &config, tool("search"))
            .expect("insert");
        let err = catalog
            .insert_tool("beta", &config, tool("search"))
            .expect_err("collision");
        assert!(matches!(err, ProxyError::NameCollision { .. }));
    }

    #[test]
    fn collision_first_wins() {
        let mut catalog = Catalog::new();
        let alpha = UpstreamConfig {
            tool_prefix: Some("shared".to_string()),
            ..UpstreamConfig::default()
        };
        let beta = UpstreamConfig {
            tool_prefix: Some("shared".to_string()),
            on_collision: CollisionPolicy::FirstWins,
            ..UpstreamConfig::default()
        };
        catalog
            .insert_tool("alpha", &alpha, tool("search"))
            .expect("insert");
        catalog
            .insert_tool("beta", &beta, tool("search"))
            .expect("skip");
        let route = catalog.get_tool("shared__search").expect("route");
        assert_eq!(route.upstream_id, "alpha");
    }

    #[test]
    fn matches_resource_template_uris() {
        let mut catalog = Catalog::new();
        let config = UpstreamConfig::default();
        let template: ResourceTemplate = serde_json::from_value(serde_json::json!({
            "uriTemplate": "db://users/{id}/profile",
            "name": "user_profile"
        }))
        .expect("template");
        catalog
            .insert_resource_template("db", &config, template)
            .expect("insert template");

        let matched = catalog
            .match_resource_template("db://users/42/profile")
            .expect("matched");
        assert_eq!(matched.upstream_id, "db");
        assert!(catalog.match_resource_template("db://orders/42").is_none());
    }
}

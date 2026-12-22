use std::borrow::Cow;
use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool, ToolAnnotations};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::catalog::Catalog;

#[doc = "Exposed name of the meta-tool that searches aggregated upstream tools."]
pub const SEARCH_TOOLS_NAME: &str = "torii_search_tools";
#[doc = "Exposed name of the meta-tool that describes one aggregated upstream tool."]
pub const DESCRIBE_TOOL_NAME: &str = "torii_describe_tool";
#[doc = "Exposed name of the meta-tool that invokes one read-only aggregated upstream tool."]
pub const CALL_READ_TOOL_NAME: &str = "torii_call_read_tool";
#[doc = "Exposed name of the meta-tool that invokes one aggregated upstream tool."]
pub const CALL_TOOL_NAME: &str = "torii_call_tool";

const DEFAULT_SEARCH_LIMIT: usize = 20;
const MAX_SEARCH_LIMIT: usize = 100;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchToolsArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    upstream: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DescribeToolArgs {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CallToolArgs {
    name: String,
    #[serde(default)]
    arguments: Option<JsonObject>,
}

#[doc = "Return true when the given tool name is a Torii meta-tool."]
pub fn is_meta_tool(name: &str) -> bool {
    matches!(
        name,
        SEARCH_TOOLS_NAME | DESCRIBE_TOOL_NAME | CALL_READ_TOOL_NAME | CALL_TOOL_NAME
    )
}

#[doc = "Return all meta-tool definitions in deterministic order."]
pub fn list_meta_tools() -> Vec<Tool> {
    vec![
        search_tools_definition(),
        describe_tool_definition(),
        call_read_tool_definition(),
        call_tool_definition(),
    ]
}

#[doc = "Return the definition of one meta-tool by name."]
pub fn get_meta_tool(name: &str) -> Option<Tool> {
    match name {
        SEARCH_TOOLS_NAME => Some(search_tools_definition()),
        DESCRIBE_TOOL_NAME => Some(describe_tool_definition()),
        CALL_READ_TOOL_NAME => Some(call_read_tool_definition()),
        CALL_TOOL_NAME => Some(call_tool_definition()),
        _ => None,
    }
}

#[doc = "Execute `torii_search_tools` against the aggregated catalog."]
pub fn execute_search_tools(
    catalog: &Catalog,
    arguments: Option<&JsonObject>,
) -> std::result::Result<CallToolResult, McpError> {
    let args: SearchToolsArgs = parse_args(arguments)?;
    let limit = args
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);

    let matches: Vec<Value> = catalog
        .search_tools(args.query.as_deref(), args.upstream.as_deref(), limit)
        .into_iter()
        .map(|(exposed_name, route)| {
            let read_only = route
                .tool
                .annotations
                .as_ref()
                .and_then(|ann| ann.read_only_hint)
                .unwrap_or(false);
            json!({
                "name": exposed_name,
                "upstream_id": route.upstream_id,
                "original_name": route.original_name,
                "read_only": read_only,
                "description": route.tool.description,
            })
        })
        .collect();

    let payload = json!({
        "count": matches.len(),
        "tools": matches,
    });
    json_success_result(payload)
}

#[doc = "Execute `torii_describe_tool` against the aggregated catalog."]
pub fn execute_describe_tool(
    catalog: &Catalog,
    arguments: Option<&JsonObject>,
) -> std::result::Result<CallToolResult, McpError> {
    let args: DescribeToolArgs = parse_args(arguments)?;
    let route = catalog
        .get_tool(&args.name)
        .ok_or_else(|| McpError::invalid_params(format!("unknown tool `{}`", args.name), None))?;

    let payload = json!({
        "name": route.tool.name,
        "upstream_id": route.upstream_id,
        "original_name": route.original_name,
        "title": route.tool.title,
        "description": route.tool.description,
        "inputSchema": route.tool.input_schema,
        "outputSchema": route.tool.output_schema,
        "annotations": route.tool.annotations,
    });
    json_success_result(payload)
}

#[doc = "Ensure the target tool is explicitly marked read-only before dispatching via `torii_call_read_tool`."]
pub fn validate_read_only_target(
    catalog: &Catalog,
    target_name: &str,
) -> std::result::Result<(), McpError> {
    let route = catalog
        .get_tool(target_name)
        .ok_or_else(|| McpError::invalid_params(format!("unknown tool `{target_name}`"), None))?;
    let is_read_only = route
        .tool
        .annotations
        .as_ref()
        .and_then(|ann| ann.read_only_hint)
        .unwrap_or(false);
    if !is_read_only {
        return Err(McpError::invalid_params(
            format!(
                "tool `{target_name}` is not marked readOnlyHint=true; use `{CALL_TOOL_NAME}` instead"
            ),
            None,
        ));
    }
    Ok(())
}

#[doc = "Parse and validate `torii_call_tool` or `torii_call_read_tool` arguments, returning `(target_name, target_arguments)`."]
pub fn parse_call_tool_args(
    arguments: Option<&JsonObject>,
) -> std::result::Result<(String, Option<JsonObject>), McpError> {
    let args: CallToolArgs = parse_args(arguments)?;
    if is_meta_tool(&args.name) {
        return Err(McpError::invalid_params(
            format!(
                "meta-tool `{}` cannot be invoked via meta dispatch",
                args.name
            ),
            None,
        ));
    }
    Ok((args.name, args.arguments))
}

fn parse_args<T: for<'de> Deserialize<'de>>(
    arguments: Option<&JsonObject>,
) -> std::result::Result<T, McpError> {
    let value = match arguments {
        Some(obj) => Value::Object(obj.clone()),
        None => Value::Object(Map::new()),
    };
    serde_json::from_value(value).map_err(|err| {
        McpError::invalid_params(format!("invalid meta-tool arguments: {err}"), None)
    })
}

fn json_success_result(payload: Value) -> std::result::Result<CallToolResult, McpError> {
    let text = serde_json::to_string_pretty(&payload).map_err(|err| {
        McpError::internal_error(format!("failed to serialize result: {err}"), None)
    })?;
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    result.structured_content = Some(payload);
    Ok(result)
}

fn schema_object(value: Value) -> Arc<JsonObject> {
    match value {
        Value::Object(map) => Arc::new(map),
        _ => Arc::new(Map::new()),
    }
}

fn search_tools_definition() -> Tool {
    Tool::new(
        Cow::Borrowed(SEARCH_TOOLS_NAME),
        Cow::Borrowed(
            "Search aggregated upstream tools by keyword or upstream identifier. Returns compact tool summaries.",
        ),
        schema_object(json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Case-insensitive substring matched against tool name, original name, upstream id, or description."
                },
                "upstream": {
                    "type": "string",
                    "description": "Optional upstream identifier filter."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 20,
                    "description": "Maximum number of matching tools to return."
                }
            },
            "additionalProperties": false
        })),
    )
}

fn describe_tool_definition() -> Tool {
    Tool::new(
        Cow::Borrowed(DESCRIBE_TOOL_NAME),
        Cow::Borrowed(
            "Return the full definition and input/output schemas for an aggregated upstream tool.",
        ),
        schema_object(json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Exposed tool name (e.g. from torii_search_tools)."
                }
            },
            "required": ["name"],
            "additionalProperties": false
        })),
    )
}

fn call_read_tool_definition() -> Tool {
    Tool::new(
        Cow::Borrowed(CALL_READ_TOOL_NAME),
        Cow::Borrowed(
            "Invoke a read-only aggregated upstream tool (requires readOnlyHint=true) by its exposed name and arguments.",
        ),
        schema_object(json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Exposed read-only tool name to invoke."
                },
                "arguments": {
                    "type": "object",
                    "description": "Arguments object passed to the target upstream tool."
                }
            },
            "required": ["name"],
            "additionalProperties": false
        })),
    )
    .annotate(ToolAnnotations::new().read_only(true).destructive(false))
}

fn call_tool_definition() -> Tool {
    Tool::new(
        Cow::Borrowed(CALL_TOOL_NAME),
        Cow::Borrowed("Invoke an aggregated upstream tool by its exposed name and arguments."),
        schema_object(json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Exposed tool name to invoke."
                },
                "arguments": {
                    "type": "object",
                    "description": "Arguments object passed to the target upstream tool."
                }
            },
            "required": ["name"],
            "additionalProperties": false
        })),
    )
    .annotate(ToolAnnotations::new().read_only(false).destructive(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::UpstreamConfig;
    use rmcp::model::Tool;

    fn sample_catalog() -> Catalog {
        let mut catalog = Catalog::new();
        let upstream: UpstreamConfig =
            toml::from_str("transport = \"stdio\"\ncommand = \"echo\"").expect("upstream config");
        let tool_a = Tool::new(
            Cow::Borrowed("search"),
            Cow::Borrowed("Search files in workspace"),
            Arc::new(Map::new()),
        );
        let tool_b = Tool::new(
            Cow::Borrowed("ping"),
            Cow::Borrowed("Health check"),
            Arc::new(Map::new()),
        );
        catalog
            .insert_tool("alpha", &upstream, tool_a)
            .expect("insert tool_a");
        catalog
            .insert_tool("alpha", &upstream, tool_b)
            .expect("insert tool_b");
        catalog
    }

    fn parse_response_json(res: &CallToolResult) -> Value {
        res.structured_content.clone().expect("structured")
    }

    #[test]
    fn lists_four_meta_tools() {
        let tools = list_meta_tools();
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(
            names,
            vec![
                SEARCH_TOOLS_NAME,
                DESCRIBE_TOOL_NAME,
                CALL_READ_TOOL_NAME,
                CALL_TOOL_NAME
            ]
        );
    }

    #[test]
    fn validate_read_only_target_enforces_annotation() {
        let mut catalog = Catalog::new();
        let upstream: UpstreamConfig =
            toml::from_str("transport = \"stdio\"\ncommand = \"echo\"").expect("upstream config");
        let ro_tool = Tool::new(
            Cow::Borrowed("read_item"),
            Cow::Borrowed("Read item"),
            Arc::new(Map::new()),
        )
        .annotate(ToolAnnotations::new().read_only(true));
        let rw_tool = Tool::new(
            Cow::Borrowed("delete_item"),
            Cow::Borrowed("Delete item"),
            Arc::new(Map::new()),
        )
        .annotate(ToolAnnotations::new().read_only(false).destructive(true));
        catalog
            .insert_tool("alpha", &upstream, ro_tool)
            .expect("insert ro_tool");
        catalog
            .insert_tool("alpha", &upstream, rw_tool)
            .expect("insert rw_tool");

        assert!(validate_read_only_target(&catalog, "alpha__read_item").is_ok());
        assert!(validate_read_only_target(&catalog, "alpha__delete_item").is_err());
        assert!(validate_read_only_target(&catalog, "alpha__missing").is_err());
    }

    #[test]
    fn search_tools_filters_by_query_and_upstream() {
        let catalog = sample_catalog();
        let mut args = Map::new();
        args.insert("query".to_string(), Value::String("workspace".to_string()));
        let res = execute_search_tools(&catalog, Some(&args)).expect("search");
        let structured = parse_response_json(&res);
        assert_eq!(structured["count"], 1);
        assert_eq!(structured["tools"][0]["name"], "alpha__search");
    }

    #[test]
    fn describe_tool_returns_schema_or_unknown_error() {
        let catalog = sample_catalog();
        let mut args = Map::new();
        args.insert("name".to_string(), Value::String("alpha__ping".to_string()));
        let res = execute_describe_tool(&catalog, Some(&args)).expect("describe");
        let structured = parse_response_json(&res);
        assert_eq!(structured["original_name"], "ping");

        let mut missing = Map::new();
        missing.insert(
            "name".to_string(),
            Value::String("alpha__missing".to_string()),
        );
        assert!(execute_describe_tool(&catalog, Some(&missing)).is_err());
    }

    #[test]
    fn parse_call_tool_args_rejects_meta_tools() {
        let mut args = Map::new();
        args.insert(
            "name".to_string(),
            Value::String(SEARCH_TOOLS_NAME.to_string()),
        );
        assert!(parse_call_tool_args(Some(&args)).is_err());

        let mut valid = Map::new();
        valid.insert("name".to_string(), Value::String("alpha__ping".to_string()));
        let (name, target_args) = parse_call_tool_args(Some(&valid)).expect("valid");
        assert_eq!(name, "alpha__ping");
        assert!(target_args.is_none());
    }
}

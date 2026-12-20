//! Optional, catalog-bound surface rendering. Action authorization belongs to the application.
use ag_ui::{ActivityMessage, Event, Message};
pub use ag_ui_a2ui::{
    A2uiVersion,
    adapters::agui::{UserAction, surfaces_in, user_action},
};
use ag_ui_a2ui::{
    Validator,
    adapters::agui::{
        Intent, RenderArgs, SURFACE_ACTIVITY_TYPE, SurfacePainter, assemble_ops,
        render_a2ui_tool_for,
    },
    agent::{CatalogConfig, CatalogDocument},
};
use sha2::{Digest, Sha256};
use stonetread_core::{
    Error, MessageId, Result, Tool, ToolContext, ToolError, ToolOutput, ToolResult,
};

#[derive(Clone, Debug)]
pub struct UiCatalog(CatalogDocument);
impl UiCatalog {
    pub fn from_json(text: &str) -> Result<Self> {
        CatalogDocument::parse(text, None, None)
            .map(Self)
            .map_err(|e| Error::invalid_argument(e.to_string()))
    }
    pub fn basic(version: A2uiVersion) -> Result<Self> {
        CatalogDocument::basic(version)
            .map(Self)
            .map_err(|e| Error::invalid_argument(e.to_string()))
    }
    #[must_use]
    pub fn keeping(self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(
            CatalogConfig::new(self.0)
                .keeping_components(names)
                .transformed()
                .clone(),
        )
    }
    #[must_use]
    pub fn version(&self) -> A2uiVersion {
        self.0.version()
    }
    #[must_use]
    pub fn json(&self) -> String {
        self.0.written()
    }
}

/// Validate every call, then commit the result and its surface snapshot together.
/// An ordered tool runs by itself, including when two renders share one model step.
pub fn render_tool(catalog: UiCatalog) -> Result<Tool> {
    let spec = render_a2ui_tool_for(catalog.version());
    let description = format!("{}\n{}", spec.description, catalog.json());
    if description.len() > 64 * 1024 {
        return Err(Error::invalid_argument(
            "A2UI tool description exceeds 64 KiB. Select components with keeping().",
        ));
    }
    Ok(Tool::builder(spec.name)
        .description(description)
        .input_schema(spec.parameters)
        .function(move |cx, args| render(cx, args, catalog.clone()))
        .open()
        .ordered()
        .idempotent())
}

async fn render(
    cx: ToolContext,
    value: serde_json::Value,
    catalog: UiCatalog,
) -> ToolResult<ToolOutput> {
    let args: RenderArgs = serde_json::from_value(value)?;
    if args.surface_id.trim().is_empty() {
        return Err(ToolError::new("surfaceId is required"));
    }
    Validator::new(catalog.0.catalog())
        .speaking(catalog.version())
        .validate_surface(&args.components, args.data.as_ref())
        .into_result()?;
    let history: Vec<_> = cx
        .activities(SURFACE_ACTIVITY_TYPE)
        .await?
        .into_iter()
        .map(|(id, content)| {
            Message::Activity(ActivityMessage {
                id: id.as_str().into(),
                activity_type: SURFACE_ACTIVITY_TYPE.into(),
                content,
                ..ActivityMessage::default()
            })
        })
        .collect();
    let mut painter = SurfacePainter::from_history(&history)?;
    let intent = match painter.surfaces().get(&args.surface_id) {
        Some(old) if !old.deleted => {
            if old.catalog_id.as_deref() != Some(catalog.0.catalog_id())
                || old.version != catalog.version().as_str()
            {
                return Err(ToolError::new(
                    "surface belongs to a different UI catalog or version",
                ));
            }
            Intent::Update
        }
        _ => Intent::Create,
    };
    let surface = args
        .into_spec(catalog.0.catalog_id())
        .with_version(catalog.version());
    let call = activity_key(cx.tool_call_id().as_str());
    let mut result = painter.settle(&call, &assemble_ops(intent, &surface))?;
    let Some(Event::ActivitySnapshot(snapshot)) = result.activities.pop() else {
        return Err(ToolError::new("missing surface snapshot"));
    };
    Ok(ToolOutput::new(result.envelope).with_activity(
        MessageId::parse(snapshot.message_id.as_str())?,
        SURFACE_ACTIVITY_TYPE,
        snapshot.content,
    ))
}

fn activity_key(call: &str) -> std::borrow::Cow<'_, str> {
    if call.len() + SURFACE_ACTIVITY_TYPE.len() + 1 > stonetread_core::id::MAX_ID_LEN {
        hex::encode(Sha256::digest(call.as_bytes())).into()
    } else {
        call.into()
    }
}

/// Find the most recent change to each surface in a visible thread.
/// Use the tool result's sequence when both the result and a delayed activity
/// describe the same change. Ignore ordinary text, including JSON-looking replies.
/// Pair with [`surfaces_in`] to exclude deleted surfaces and check the catalog.
#[must_use]
pub fn surface_positions(
    messages: &[stonetread_core::StoredMessage],
) -> std::collections::BTreeMap<String, u64> {
    use ag_ui_a2ui::adapters::agui::{operations_in, surface_activity_id};
    let mut positions = std::collections::BTreeMap::new();
    let mut painted = std::collections::HashSet::new();
    for m in messages {
        if m.incomplete || m.for_agent.is_some() || !m.visible {
            continue;
        }
        let Some(wire) = crate::wire::message(m, Some(m.seq)) else {
            continue;
        };
        let Some(operations) = operations_in(&wire) else {
            continue;
        };
        if let Some(call) = &m.tool_call_id {
            painted.insert(surface_activity_id(&activity_key(call.as_str())).to_string());
        } else if painted.contains(m.id.as_str()) {
            continue;
        }
        for operation in operations {
            if let Some(surface) = operation.surface_id() {
                positions.insert(surface.to_owned(), m.seq);
            }
        }
    }
    positions
}

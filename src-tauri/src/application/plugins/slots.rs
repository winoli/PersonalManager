use super::rows::{require_live_row, row_text};
use super::*;
use crate::protocol::manifest_loader::{ContributionSlot, Contributions, Manifest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Contribution views (serializable snapshots stored in registered_scripts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct SlotTargetView {
    pub manifest_ids: Vec<String>,
    pub kinds: Vec<String>,
}

impl SlotTargetView {
    pub(super) fn is_empty(&self) -> bool {
        self.manifest_ids.is_empty() && self.kinds.is_empty()
    }

    pub(super) fn matches(&self, target_manifest_id: &str, target_kind: &str) -> bool {
        self.manifest_ids.iter().any(|id| id == target_manifest_id)
            || self.kinds.iter().any(|kind| kind == target_kind)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ContributionSlotView {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renderer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SlotTargetView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ContributionsView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_root: Option<String>,
    pub sidebar_pages: Vec<ContributionSlotView>,
    pub dashboard_widgets: Vec<ContributionSlotView>,
    pub detail_tabs: Vec<ContributionSlotView>,
    pub detail_actions: Vec<ContributionSlotView>,
    pub themes: Vec<ThemeSpecView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ThemeSpecView {
    pub id: String,
    pub name: String,
    pub appearance: String,
    pub extends: String,
    pub file: String,
}

pub(super) fn slot_view(slot: &ContributionSlot) -> ContributionSlotView {
    ContributionSlotView {
        id: slot.id.clone(),
        title: slot.title.clone(),
        label: slot.label.clone(),
        icon: slot.icon.clone(),
        order: slot.order,
        size: slot.size.clone(),
        renderer: slot.renderer.clone(),
        source: slot.source.clone(),
        entry: slot.entry.clone(),
        action_id: slot.action_id.clone(),
        refresh_seconds: slot.refresh_seconds,
        path: slot.path.clone(),
        kind: slot.kind.clone(),
        view_id: slot.view_id.clone(),
        target: slot.target.as_ref().map(|target| SlotTargetView {
            manifest_ids: target.manifest_ids.clone().unwrap_or_default(),
            kinds: target.kinds.clone().unwrap_or_default(),
        }),
    }
}

impl ContributionsView {
    pub fn from_manifest(manifest: &Manifest) -> Self {
        let Some(contributions) = &manifest.contributions else {
            return Self::default();
        };
        contributions_view(contributions)
    }
}

pub(super) fn contributions_view(contributions: &Contributions) -> ContributionsView {
    ContributionsView {
        ui_root: contributions.ui_root.clone(),
        sidebar_pages: contributions.sidebar_pages.iter().map(slot_view).collect(),
        dashboard_widgets: contributions
            .dashboard_widgets
            .iter()
            .map(slot_view)
            .collect(),
        detail_tabs: contributions.detail_tabs.iter().map(slot_view).collect(),
        detail_actions: contributions.detail_actions.iter().map(slot_view).collect(),
        themes: contributions
            .themes
            .iter()
            .map(|theme| ThemeSpecView {
                id: theme.id.clone(),
                name: theme.name.clone(),
                appearance: theme.appearance.clone(),
                extends: theme.extends.clone(),
                file: theme.file.clone(),
            })
            .collect(),
    }
}

/// The five contribution slot families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum PluginSlotKind {
    SidebarPages,
    DashboardWidgets,
    DetailTabs,
    DetailActions,
    Themes,
}

impl PluginSlotKind {
    pub fn all() -> [PluginSlotKind; 5] {
        [
            Self::SidebarPages,
            Self::DashboardWidgets,
            Self::DetailTabs,
            Self::DetailActions,
            Self::Themes,
        ]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SidebarPages => "sidebarPages",
            Self::DashboardWidgets => "dashboardWidgets",
            Self::DetailTabs => "detailTabs",
            Self::DetailActions => "detailActions",
            Self::Themes => "themes",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct EnabledSlots {
    pub sidebar_pages: BTreeMap<String, bool>,
    pub dashboard_widgets: BTreeMap<String, bool>,
    pub detail_tabs: BTreeMap<String, bool>,
    pub detail_actions: BTreeMap<String, bool>,
    pub themes: BTreeMap<String, bool>,
}

impl EnabledSlots {
    pub(super) fn map(&self, kind: PluginSlotKind) -> &BTreeMap<String, bool> {
        match kind {
            PluginSlotKind::SidebarPages => &self.sidebar_pages,
            PluginSlotKind::DashboardWidgets => &self.dashboard_widgets,
            PluginSlotKind::DetailTabs => &self.detail_tabs,
            PluginSlotKind::DetailActions => &self.detail_actions,
            PluginSlotKind::Themes => &self.themes,
        }
    }

    pub(super) fn map_mut(&mut self, kind: PluginSlotKind) -> &mut BTreeMap<String, bool> {
        match kind {
            PluginSlotKind::SidebarPages => &mut self.sidebar_pages,
            PluginSlotKind::DashboardWidgets => &mut self.dashboard_widgets,
            PluginSlotKind::DetailTabs => &mut self.detail_tabs,
            PluginSlotKind::DetailActions => &mut self.detail_actions,
            PluginSlotKind::Themes => &mut self.themes,
        }
    }

    pub fn is_enabled(&self, kind: PluginSlotKind, id: &str) -> bool {
        self.map(kind).get(id).copied().unwrap_or(false)
    }

    pub(super) fn initial(contributions: &ContributionsView) -> Self {
        let mut slots = Self::default();
        for (kind, ids) in [
            (
                PluginSlotKind::SidebarPages,
                contributions
                    .sidebar_pages
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
            ),
            (
                PluginSlotKind::DashboardWidgets,
                contributions
                    .dashboard_widgets
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
            ),
            (
                PluginSlotKind::DetailTabs,
                contributions
                    .detail_tabs
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
            ),
            (
                PluginSlotKind::DetailActions,
                contributions
                    .detail_actions
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
            ),
            (
                PluginSlotKind::Themes,
                contributions.themes.iter().map(|t| t.id.clone()).collect(),
            ),
        ] {
            for id in ids {
                slots.map_mut(kind).insert(id, true);
            }
        }
        slots
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub(super) fn declared_ids(&self, kind: PluginSlotKind) -> Vec<String> {
        self.map(kind).keys().cloned().collect()
    }
}

/// User-confirmed cross-registration target snapshot for one detail slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthorizedTarget {
    pub slot_id: String,
    pub manifest_ids: Vec<String>,
    pub kinds: Vec<String>,
}

impl AuthorizedTarget {
    pub(super) fn normalized(mut self) -> Self {
        self.manifest_ids.sort();
        self.manifest_ids.dedup();
        self.kinds.sort();
        self.kinds.dedup();
        self
    }

    pub(super) fn matches(&self, target_manifest_id: &str, target_kind: &str) -> bool {
        self.manifest_ids.iter().any(|id| id == target_manifest_id)
            || self.kinds.iter().any(|kind| kind == target_kind)
    }
}

pub(super) fn initial_authorized_targets(
    contributions: &ContributionsView,
) -> Vec<AuthorizedTarget> {
    let mut targets = Vec::new();
    for slot in contributions
        .detail_tabs
        .iter()
        .chain(contributions.detail_actions.iter())
    {
        if let Some(target) = &slot.target {
            targets.push(
                AuthorizedTarget {
                    slot_id: slot.id.clone(),
                    manifest_ids: target.manifest_ids.clone(),
                    kinds: target.kinds.clone(),
                }
                .normalized(),
            );
        }
    }
    targets.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
    targets
}

pub(super) fn declared_targets(
    contributions: &ContributionsView,
) -> BTreeMap<String, SlotTargetView> {
    let mut map = BTreeMap::new();
    for slot in contributions
        .detail_tabs
        .iter()
        .chain(contributions.detail_actions.iter())
    {
        if let Some(target) = &slot.target {
            if !target.is_empty() {
                map.insert(slot.id.clone(), target.clone());
            }
        }
    }
    map
}

pub(super) fn declared_slot_ids(
    contributions: &ContributionsView,
    kind: PluginSlotKind,
) -> Vec<String> {
    match kind {
        PluginSlotKind::SidebarPages => contributions
            .sidebar_pages
            .iter()
            .map(|s| s.id.clone())
            .collect(),
        PluginSlotKind::DashboardWidgets => contributions
            .dashboard_widgets
            .iter()
            .map(|s| s.id.clone())
            .collect(),
        PluginSlotKind::DetailTabs => contributions
            .detail_tabs
            .iter()
            .map(|s| s.id.clone())
            .collect(),
        PluginSlotKind::DetailActions => contributions
            .detail_actions
            .iter()
            .map(|s| s.id.clone())
            .collect(),
        PluginSlotKind::Themes => contributions.themes.iter().map(|t| t.id.clone()).collect(),
    }
}

impl<'a> PluginHostService<'a> {
    pub fn contributions_for_target(
        &self,
        target_registration_id: &str,
    ) -> Result<PluginContributionsForTarget, PluginError> {
        let target = require_live_row(self.db, target_registration_id)?;
        let target_manifest_id = target.manifest_id.clone();
        let target_kind = target.kind.clone();
        let rows = self
            .db
            .read_json(
                "SELECT id, manifest_id, name, kind, manifest_json, contributions_json,
                        permissions_json, enabled_slots_json, authorized_targets_json
                 FROM registered_scripts
                 WHERE removed_at IS NULL AND available = 1
                   AND contributions_json IS NOT NULL
                 ORDER BY name COLLATE NOCASE, id",
                &[],
            )
            .map_err(PluginError::storage)?;
        let mut result = PluginContributionsForTarget::default();
        for row in rows {
            let registration_id = row_text(&row, "id");
            let manifest_id = row_text(&row, "manifest_id");
            let plugin_name = row_text(&row, "name");
            let source_kind = row_text(&row, "kind");
            let contributions: ContributionsView = row
                .get("contributions_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let enabled: EnabledSlots = row
                .get("enabled_slots_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let authorized: Vec<AuthorizedTarget> = row
                .get("authorized_targets_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let same_registration = registration_id == target_registration_id;
            for slot in &contributions.detail_tabs {
                if !enabled.is_enabled(PluginSlotKind::DetailTabs, &slot.id) {
                    continue;
                }
                let allowed = if same_registration {
                    // A task/service's own detail tabs attach to itself.
                    source_kind != "plugin" || slot.target.is_none()
                } else if source_kind == "plugin" {
                    slot.target.as_ref().is_some_and(|declared| {
                        declared.matches(&target_manifest_id, &target_kind)
                            && authorized
                                .iter()
                                .find(|target| target.slot_id == slot.id)
                                .is_some_and(|approved| {
                                    approved.matches(&target_manifest_id, &target_kind)
                                })
                    })
                } else {
                    false
                };
                if !allowed {
                    continue;
                }
                result.tabs.push(PluginContributionTab {
                    plugin_registration_id: registration_id.clone(),
                    plugin_manifest_id: manifest_id.clone(),
                    plugin_name: plugin_name.clone(),
                    slot_id: slot.id.clone(),
                    title: slot.title.clone().unwrap_or_else(|| slot.id.clone()),
                    renderer: slot.renderer.clone(),
                    source: slot.source.clone(),
                    entry: slot.entry.clone(),
                    action_id: slot.action_id.clone(),
                    target_manifest_id: target_manifest_id.clone(),
                    target_kind: target_kind.clone(),
                });
            }
            for slot in &contributions.detail_actions {
                if !enabled.is_enabled(PluginSlotKind::DetailActions, &slot.id) {
                    continue;
                }
                let allowed = if same_registration {
                    source_kind != "plugin" || slot.target.is_none()
                } else if source_kind == "plugin" {
                    slot.target.as_ref().is_some_and(|declared| {
                        declared.matches(&target_manifest_id, &target_kind)
                            && authorized
                                .iter()
                                .find(|target| target.slot_id == slot.id)
                                .is_some_and(|approved| {
                                    approved.matches(&target_manifest_id, &target_kind)
                                })
                    })
                } else {
                    false
                };
                if !allowed {
                    continue;
                }
                result.actions.push(PluginContributionAction {
                    plugin_registration_id: registration_id.clone(),
                    plugin_manifest_id: manifest_id.clone(),
                    plugin_name: plugin_name.clone(),
                    slot_id: slot.id.clone(),
                    label: slot.label.clone().unwrap_or_else(|| slot.id.clone()),
                    kind: slot.kind.clone(),
                    action_id: slot.action_id.clone(),
                    view_id: slot.view_id.clone(),
                });
            }
        }
        Ok(result)
    }
}

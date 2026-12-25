// Copyright 2026 TIER IV, inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Registry of the design entities of a workspace: every configuration by name, the selection among the
//! configurations declaring one name, and the variants merged onto their bases.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use awsd_base::paths::canonical_path;
use awsd_base::{format_source, ospath, pyfmt, Error, ErrorKind, Logger, Map, Result, SourceLocation, Value};
use awsd_schema::check_format_version;
use indexmap::IndexMap;

use crate::model::config::{Config, ConfigCommon, ConfigSubType, ConfigType, EXPERIMENTAL_FILE_SUFFIXES};
use crate::parser::data_parser::{hashable, ConfigParser};
use crate::parser::data_validator::{entity_name_decode, split_package_qualifier};
use crate::parser::yaml_parser::yaml_parser;
use crate::registry::variant_resolver::{
    inherit_reference_packages, EeArchitectureVariantResolver, ModuleVariantResolver, NodeVariantResolver,
    SystemVariantResolver,
};

static LOGGER: Logger = Logger::new("autoware_system_designer.registry.config_registry");

/// Build a human-readable hint listing files with version mismatches.
///
/// Each entry in `mismatch_files` is `(file_path, file_version, supported_version)`.
pub fn format_mismatch_hint(mismatch_files: &[(String, String, String)]) -> String {
    let file_list = mismatch_files
        .iter()
        .map(|(fpath, file_ver, supported_ver)| format!("  {fpath}  (file: {file_ver}, supported: {supported_ver})"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Note: the following design files use a newer format version \
         than this tool supports.  This may have contributed to the error:\n\
         {file_list}"
    )
}

/// Distance stand-in when no anchor is known, leaving load order to break the tie.
pub const UNRANKED: usize = 1 << 20;

/// `Path(text).parts`: the root of an absolute path, then its components.
fn path_parts(path: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = Vec::new();
    if path.starts_with('/') {
        parts.push("/");
    }
    parts.extend(path.split('/').filter(|part| !part.is_empty() && *part != "."));
    parts
}

/// `Path(text).parent` of a path written as `Path` writes it.
fn path_parent(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_string(),
        Some(index) => path[..index].to_string(),
        None => ".".to_string(),
    }
}

/// Number of steps between two paths, walking up to their common ancestor and back down.
pub fn path_distance(anchor: &str, target: &str) -> usize {
    let anchor_parts = path_parts(anchor);
    let target_parts = path_parts(target);
    let shared = anchor_parts
        .iter()
        .zip(&target_parts)
        .take_while(|(left, right)| left == right)
        .count();
    (anchor_parts.len() - shared) + (target_parts.len() - shared)
}

/// Nearest ancestor holding a package.xml; the containing directory when none is found.
///
/// The answer for a path is kept for the life of the thread.
fn package_root(path: &str) -> String {
    thread_local! {
        static ROOTS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    }
    if let Some(root) = ROOTS.with(|roots| roots.borrow().get(path).cloned()) {
        return root;
    }
    let start = if ospath::is_file(path) {
        path_parent(path)
    } else {
        path.to_string()
    };
    let mut root = start.clone();
    let mut candidate = start;
    loop {
        if ospath::is_file(&ospath::join2(&candidate, "package.xml")) {
            root = candidate;
            break;
        }
        let parent = path_parent(&candidate);
        if parent == candidate {
            break;
        }
        candidate = parent;
    }
    ROOTS.with(|roots| roots.borrow_mut().insert(path.to_string(), root.clone()));
    root
}

/// Tree distance between the packages owning two paths; layout inside a package does not count.
pub fn package_distance(anchor: &str, target: &str) -> usize {
    path_distance(&package_root(anchor), &package_root(target))
}

/// Ranking inputs for picking one config among several declaring the same name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionPolicy {
    pub anchor_dir: Option<String>,
    pub preferred_package: Option<String>,
}

impl SelectionPolicy {
    /// Preferred package first, then package proximity to the anchor; lower wins.
    pub fn rank(&self, config: &ConfigCommon) -> (u8, usize) {
        let preferred = self
            .preferred_package
            .as_deref()
            .is_some_and(|package| !package.is_empty() && config.package.as_deref() == Some(package));
        let tier = if preferred { 0 } else { 1 };
        match &self.anchor_dir {
            None => (tier, UNRANKED),
            Some(anchor_dir) => {
                let target = ospath::pathlib_str(&canonical_path(&config.file_path.to_string_lossy()));
                (tier, package_distance(anchor_dir, &target))
            }
        }
    }
}

/// Every config declaring one full_name, in load order. Selection is memoized on first use.
///
/// A bare reference shares one ranked selection; a package-qualified reference, or a bare one from a package
/// declaring the name, picks within that package, memoized per package.
#[derive(Debug)]
pub struct EntityGroup {
    pub full_name: String,
    pub name: String,
    pub entity_type: String,
    pub candidates: Vec<Rc<Config>>,
    selected: RefCell<Option<Rc<Config>>>,
    pinned: RefCell<IndexMap<String, Rc<Config>>>,
    /// Picks for the base of a variant, and whether one had several candidates.
    bases: RefCell<Vec<Rc<Config>>>,
    ambiguous_base: Cell<bool>,
}

impl EntityGroup {
    pub fn new(
        full_name: impl Into<String>,
        name: impl Into<String>,
        entity_type: impl Into<String>,
        candidates: Vec<Rc<Config>>,
    ) -> EntityGroup {
        EntityGroup {
            full_name: full_name.into(),
            name: name.into(),
            entity_type: entity_type.into(),
            candidates,
            selected: RefCell::new(None),
            pinned: RefCell::new(IndexMap::new()),
            bases: RefCell::new(Vec::new()),
            ambiguous_base: Cell::new(false),
        }
    }

    pub fn is_duplicated(&self) -> bool {
        self.candidates.len() > 1
    }

    pub fn used(&self) -> bool {
        self.selected.borrow().is_some() || !self.pinned.borrow().is_empty() || !self.bases.borrow().is_empty()
    }

    /// Memoized selection; None until the group is resolved.
    pub fn selected(&self) -> Option<Rc<Config>> {
        self.selected.borrow().clone()
    }

    /// Whether a pick for the base of a variant had several candidates.
    pub fn ambiguous_base(&self) -> bool {
        self.ambiguous_base.get()
    }

    /// Every memoized pick, bare selection first, without repeats.
    pub fn in_use(&self) -> Vec<Rc<Config>> {
        let mut picks: Vec<Rc<Config>> = Vec::new();
        let selected = self.selected.borrow();
        let pinned = self.pinned.borrow();
        let bases = self.bases.borrow();
        for config in selected.iter().chain(pinned.values()).chain(bases.iter()) {
            if !picks.iter().any(|pick| Rc::ptr_eq(pick, config)) {
                picks.push(Rc::clone(config));
            }
        }
        picks
    }

    fn package_candidates(&self, package: &str) -> Result<Vec<Rc<Config>>> {
        let matches: Vec<Rc<Config>> = self
            .candidates
            .iter()
            .filter(|candidate| candidate.package.as_deref() == Some(package))
            .cloned()
            .collect();
        if matches.is_empty() {
            let declaring: BTreeSet<&str> = self
                .candidates
                .iter()
                .filter_map(|candidate| candidate.package.as_deref().filter(|package| !package.is_empty()))
                .collect();
            let declaring: Vec<&str> = declaring.into_iter().collect();
            return Err(Error::validation(format!(
                "Entity '{}' is not declared in package '{package}'. Packages declaring it: {}",
                self.full_name,
                pyfmt::str_list_repr(&declaring)
            )));
        }
        Ok(matches)
    }

    /// Best candidate under `policy`, load order breaking ties; `package` restricts the candidates to that
    /// package. Leaves the group unused.
    pub fn choose(&self, policy: &SelectionPolicy, package: Option<&str>) -> Result<Rc<Config>> {
        let candidates = match package {
            Some(package) => {
                if let Some(pinned) = self.pinned.borrow().get(package) {
                    return Ok(Rc::clone(pinned));
                }
                self.package_candidates(package)?
            }
            None => {
                if let Some(selected) = self.selected.borrow().as_ref() {
                    return Ok(Rc::clone(selected));
                }
                self.candidates.clone()
            }
        };
        candidates
            .iter()
            .enumerate()
            .min_by_key(|(index, candidate)| (policy.rank(candidate), *index))
            .map(|(_, candidate)| Rc::clone(candidate))
            .ok_or_else(|| Error::unexpected_class("ValueError", "min() iterable argument is empty"))
    }

    /// Select and memoize; the flag marks the first resolution, which gates reporting.
    pub fn resolve(&self, policy: &SelectionPolicy, package: Option<&str>) -> Result<(Rc<Config>, bool)> {
        if let Some(package) = package {
            if let Some(pinned) = self.pinned.borrow().get(package) {
                return Ok((Rc::clone(pinned), false));
            }
            let chosen = self.choose(policy, Some(package))?;
            self.pinned.borrow_mut().insert(package.to_string(), Rc::clone(&chosen));
            return Ok((chosen, true));
        }
        if let Some(selected) = self.selected.borrow().as_ref() {
            return Ok((Rc::clone(selected), false));
        }
        let chosen = self.choose(policy, None)?;
        *self.selected.borrow_mut() = Some(Rc::clone(&chosen));
        Ok((chosen, true))
    }

    /// Definition the bare base of `variant` names; None when `variant` is the only candidate.
    ///
    /// The definition of the preferred package, then of the package of `variant`, original or variant;
    /// otherwise the nearest one, original definitions first.
    pub fn resolve_base(&self, policy: &SelectionPolicy, variant: &Rc<Config>) -> Option<Rc<Config>> {
        let mut others: Vec<Rc<Config>> = self
            .candidates
            .iter()
            .filter(|candidate| !Rc::ptr_eq(candidate, variant))
            .cloned()
            .collect();
        if others.is_empty() {
            return None;
        }
        let scopes = [policy.preferred_package.as_deref(), variant.package.as_deref()];
        let mut scoped = false;
        for package in scopes.into_iter().flatten().filter(|package| !package.is_empty()) {
            let declared: Vec<Rc<Config>> = others
                .iter()
                .filter(|candidate| candidate.package.as_deref() == Some(package))
                .cloned()
                .collect();
            if !declared.is_empty() {
                others = declared;
                scoped = true;
                break;
            }
        }
        if !scoped {
            let originals: Vec<Rc<Config>> = others
                .iter()
                .filter(|candidate| candidate.sub_type.as_deref() != Some(ConfigSubType::VARIANT))
                .cloned()
                .collect();
            if !originals.is_empty() {
                others = originals;
            }
        }
        let best = others
            .iter()
            .enumerate()
            .min_by_key(|(index, candidate)| (policy.rank(candidate), *index))
            .map(|(_, candidate)| Rc::clone(candidate))?;
        self.bases.borrow_mut().push(Rc::clone(&best));
        if others.len() > 1 {
            self.ambiguous_base.set(true);
        }
        Some(best)
    }

    /// Candidate list with '->' on every pick in use.
    pub fn describe(&self) -> String {
        let picks = self.in_use();
        self.candidates
            .iter()
            .map(|candidate| {
                let mark = if picks.iter().any(|pick| Rc::ptr_eq(pick, candidate)) {
                    "->"
                } else {
                    "  "
                };
                let package = match candidate.package.as_deref().filter(|package| !package.is_empty()) {
                    Some(package) => format!("  [{package}]"),
                    None => String::new(),
                };
                format!("  {mark} {}{package}", candidate.file_path.display())
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Human-readable listing of duplicated names, '->' marking the definition in use.
pub fn format_duplicate_report(groups: &[Rc<EntityGroup>]) -> String {
    groups
        .iter()
        .map(|group| format!("Duplicate entity '{}':\n{}", group.full_name, group.describe()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a registry is made with besides its design files.
#[derive(Clone, Debug, Default)]
pub struct RegistryOptions {
    /// Install share directory of each package.
    pub package_paths: IndexMap<String, String>,
    /// Package owning each design file.
    pub file_package_map: IndexMap<String, String>,
    /// Source directory of each package the manifests record one for.
    pub package_source_paths: IndexMap<String, String>,
    /// The `workspace` list of a workspace.yaml.
    pub workspace_config: Option<Vec<Value>>,
    pub strict: bool,
    /// Anchor duplicated candidates are ranked against.
    pub anchor_dir: Option<String>,
}

/// Collection for managing multiple entity data structures with efficient lookup methods.
///
/// A configuration is handed out as the `Rc` the registry holds: two lookups of one definition give one
/// configuration (`Rc::ptr_eq`).
#[derive(Debug)]
pub struct ConfigRegistry {
    /// Sole entity store: full_name → every config declaring that name. A name is duplicated when its group
    /// holds more than one candidate; which one wins is decided lazily, on use.
    pub entities: IndexMap<String, Rc<EntityGroup>>,
    pub package_paths: IndexMap<String, String>,
    pub file_package_map: IndexMap<String, String>,
    package_source_paths: RefCell<IndexMap<String, Option<String>>>,
    canonical_package_paths: RefCell<Option<IndexMap<String, String>>>,
    /// Variant configs merged onto their base, by identity of the variant's own config.
    resolved_variants: RefCell<HashMap<*const Config, Rc<Config>>>,
    /// Files read since recording started: design files of looked up entities and files of the system.
    read_files: RefCell<BTreeSet<String>>,
    /// Design file of the base of each resolved variant, by the variant's design file.
    base_files: RefCell<HashMap<String, String>>,
    /// Name of the package currently being built/exported (deployment package).
    deployment_package_name: RefCell<Option<String>>,
    /// Workspace provider resolution map: provider -> "source" | "installed"
    provider_resolution_map: Map,
    /// Files whose format version is newer than the tool supports, each with its version and the supported
    /// one. Populated while the entities are loaded; surfaced to the user when the build fails.
    pub newer_version_files: Vec<(String, String, String)>,
    pub strict: bool,
    /// Anchor duplicated candidates are ranked against; assignable until the first lookup.
    anchor_dir: RefCell<Option<String>>,
    parser: ConfigParser,
}

impl ConfigRegistry {
    /// The registry of the entities the design files declare.
    pub fn new(config_yaml_file_paths: &[String], options: RegistryOptions) -> Result<ConfigRegistry> {
        let mut provider_resolution_map = Map::new();
        for entry in options.workspace_config.iter().flatten() {
            if let Value::Map(entry) = entry {
                if let (Some(provider), Some(resolution)) = (entry.get("provider"), entry.get("resolution")) {
                    provider_resolution_map.insert(hashable(provider)?.clone(), resolution.clone());
                }
            }
        }

        let mut registry = ConfigRegistry {
            entities: IndexMap::new(),
            package_paths: options.package_paths,
            file_package_map: options.file_package_map,
            package_source_paths: RefCell::new(
                options
                    .package_source_paths
                    .into_iter()
                    .map(|(name, path)| (name, Some(path)))
                    .collect(),
            ),
            canonical_package_paths: RefCell::new(None),
            resolved_variants: RefCell::new(HashMap::new()),
            read_files: RefCell::new(BTreeSet::new()),
            base_files: RefCell::new(HashMap::new()),
            deployment_package_name: RefCell::new(None),
            provider_resolution_map,
            newer_version_files: Vec::new(),
            strict: options.strict,
            anchor_dir: RefCell::new(options.anchor_dir),
            parser: ConfigParser::default(),
        };
        registry.load_entities(config_yaml_file_paths)?;
        registry.log_duplicate_scan();
        Ok(registry)
    }

    /// Name of the package currently being built/exported (deployment package).
    pub fn deployment_package_name(&self) -> Option<String> {
        self.deployment_package_name.borrow().clone()
    }

    pub fn set_deployment_package_name(&self, package: Option<String>) {
        *self.deployment_package_name.borrow_mut() = package;
    }

    /// Anchor duplicated candidates are ranked against.
    pub fn anchor_dir(&self) -> Option<String> {
        self.anchor_dir.borrow().clone()
    }

    /// Set the anchor duplicated candidates are ranked against; it takes effect until the first lookup.
    pub fn set_anchor_dir(&self, anchor_dir: Option<String>) {
        *self.anchor_dir.borrow_mut() = anchor_dir;
    }

    /// Current ranking inputs for duplicated names.
    pub fn selection_policy(&self) -> SelectionPolicy {
        SelectionPolicy {
            anchor_dir: self
                .anchor_dir
                .borrow()
                .as_deref()
                .filter(|anchor_dir| !anchor_dir.is_empty())
                .map(|anchor_dir| ospath::pathlib_str(&canonical_path(anchor_dir))),
            preferred_package: self.deployment_package_name(),
        }
    }

    /// Load entities from configuration files.
    fn load_entities(&mut self, config_yaml_file_paths: &[String]) -> Result<()> {
        let mut groups: IndexMap<String, EntityGroup> = IndexMap::new();
        for file_path in config_yaml_file_paths {
            LOGGER.debug(format!("Loading entity from: {file_path}"));
            let experimental = EXPERIMENTAL_FILE_SUFFIXES
                .iter()
                .any(|suffix| file_path.ends_with(suffix));
            let src = SourceLocation::file(ospath::pathlib_str(file_path));

            // Format version gate.
            // A file whose version cannot be read is left to the parser, which reports the real error.
            if let Ok(raw_ver) = yaml_parser().peek(file_path, "autoware_system_design_format") {
                let ver_result = check_format_version(Some(&raw_ver));
                if !ver_result.compatible {
                    // Major version mismatch → stop immediately
                    if experimental {
                        LOGGER.warning(format!(
                            "Skipping E/E design file: {}{}",
                            ver_result.message,
                            format_source(Some(&src))
                        ));
                        continue;
                    }
                    return Err(Error::format_version(format!(
                        "{}{}",
                        ver_result.message,
                        format_source(Some(&src))
                    )));
                }
                if ver_result.newer {
                    // Version newer than tool → warn and track
                    LOGGER.warning(format!("{}{}", ver_result.message, format_source(Some(&src))));
                    let text = |version: Option<awsd_schema::SemanticVersion>| {
                        version.map_or_else(|| "None".to_string(), |version| version.to_string())
                    };
                    self.newer_version_files.push((
                        file_path.clone(),
                        text(ver_result.file_version),
                        text(ver_result.supported_version),
                    ));
                }
            }

            match self.load_entity(file_path) {
                Ok(entity_data) => {
                    let group = groups.entry(entity_data.full_name.clone()).or_insert_with(|| {
                        EntityGroup::new(
                            entity_data.full_name.clone(),
                            entity_data.name.clone(),
                            entity_data.entity_type.clone(),
                            Vec::new(),
                        )
                    });
                    group.candidates.push(Rc::new(entity_data));
                }
                Err(error) => {
                    if experimental {
                        LOGGER.warning(format!(
                            "Skipping E/E design file that fails to load: {}{}",
                            error.message,
                            format_source(Some(&src))
                        ));
                        continue;
                    }
                    let mut error = error.annotate(
                        format!("loading design file {file_path}"),
                        Some(src),
                        ErrorKind::Validation,
                    );
                    // Newer-version files loaded so far may be related to the failure.
                    if !self.newer_version_files.is_empty() {
                        error.add_hint(format_mismatch_hint(&self.newer_version_files));
                    }
                    return Err(error);
                }
            }
        }
        self.entities = groups
            .into_iter()
            .map(|(full_name, group)| (full_name, Rc::new(group)))
            .collect();
        Ok(())
    }

    /// The configuration of one design file, with the package owning the file and the resolution of the
    /// provider of a node.
    fn load_entity(&self, file_path: &str) -> Result<Config> {
        let mut entity_data = self.parser.parse_entity_file(file_path)?;

        // Set package name if available
        let own_path = entity_data.file_path.to_string_lossy().into_owned();
        if !own_path.is_empty() {
            if let Some(package) = self.file_package_map.get(&own_path) {
                entity_data.package = Some(package.clone());
            }
        }

        // For node entities, resolve the provider against the workspace config
        if let Config::Node(node) = &mut entity_data {
            if let Some(provider) = node.package_provider.as_deref().filter(|provider| !provider.is_empty()) {
                if let Some(resolution) = self.provider_resolution_map.get(provider).filter(|r| r.truthy()) {
                    node.package_resolution = Some(resolution.py_str());
                }
            }
        }
        Ok(entity_data)
    }

    /// Start a new record of the files a build reads.
    pub fn start_recording_files(&self) {
        self.read_files.borrow_mut().clear();
    }

    /// Record a file a build reads.
    pub fn record_file(&self, file_path: &str) {
        self.read_files.borrow_mut().insert(file_path.to_string());
    }

    /// Files recorded since the recording started, the base designs of variants included; sorted.
    pub fn recorded_files(&self) -> Vec<String> {
        let mut files = self.read_files.borrow().clone();
        let base_files = self.base_files.borrow();
        let bases: Vec<String> = files.iter().filter_map(|path| base_files.get(path).cloned()).collect();
        files.extend(bases);
        files.into_iter().collect()
    }

    /// The memoized selection of every group this deployment resolved.
    pub fn iter_used_configs(&self) -> Vec<Rc<Config>> {
        self.entities.values().flat_map(|group| group.in_use()).collect()
    }

    /// Every duplicated name in the scan, whether the deployment reaches it or not.
    pub fn all_duplicates(&self) -> Vec<Rc<EntityGroup>> {
        self.entities
            .values()
            .filter(|group| group.is_duplicated())
            .cloned()
            .collect()
    }

    /// Duplicated names this deployment resolved by a bare reference; package-qualified picks and names the
    /// deployment package declares are explicit.
    pub fn used_duplicates(&self) -> Vec<Rc<EntityGroup>> {
        self.entities
            .values()
            .filter(|group| {
                group.ambiguous_base()
                    || (group.is_duplicated() && group.selected().is_some() && !self.declared_by_deployment(group))
            })
            .cloned()
            .collect()
    }

    /// Whether the deployment package declares the name once, so a bare reference names that definition.
    pub fn declared_by_deployment(&self, group: &EntityGroup) -> bool {
        let package = self.deployment_package_name.borrow();
        match package.as_deref().filter(|package| !package.is_empty()) {
            Some(package) => {
                group
                    .candidates
                    .iter()
                    .filter(|candidate| candidate.package.as_deref() == Some(package))
                    .count()
                    == 1
            }
            None => false,
        }
    }

    /// Package a bare reference from `referrer_package` names: the referrer's own, when it declares the name
    /// once and the deployment package does not declare it.
    fn referrer_scope(&self, group: &EntityGroup, referrer_package: Option<&str>) -> Option<String> {
        let referrer_package = referrer_package.filter(|package| !package.is_empty())?;
        if !group.is_duplicated() {
            return None;
        }
        let deployment = self.deployment_package_name.borrow();
        if let Some(deployment) = deployment.as_deref().filter(|deployment| !deployment.is_empty()) {
            if group
                .candidates
                .iter()
                .any(|candidate| candidate.package.as_deref() == Some(deployment))
            {
                return None;
            }
        }
        let declared = group
            .candidates
            .iter()
            .filter(|candidate| candidate.package.as_deref() == Some(referrer_package))
            .count();
        if declared != 1 {
            return None;
        }
        Some(referrer_package.to_string())
    }

    /// Workspace-wide collision summary; the deployment-relevant subset is reported on use.
    fn log_duplicate_scan(&self) {
        if !LOGGER.debug_enabled() {
            return;
        }
        let duplicates = self.all_duplicates();
        if duplicates.is_empty() {
            return;
        }
        LOGGER.debug(format!(
            "{} duplicated entity name(s) in the scan; candidates in load order:\n{}",
            duplicates.len(),
            format_duplicate_report(&duplicates)
        ));
    }

    /// Surface a duplicated name at the point the deployed system first uses it.
    fn report_duplicate(&self, group: &EntityGroup, chosen: &Config) {
        let message = format!(
            "Duplicate entity '{}' is used by this deployment; '->' marks the definition in use:\n{}",
            group.full_name,
            group.describe()
        );
        let source = SourceLocation::of(chosen.source_map.as_ref(), Some(&chosen.file_path), Some("/name"));
        LOGGER.warning(format!("{message}{}", format_source(Some(&source))));
    }

    /// Group registered under name.config_type; the name may carry a package qualifier and the type suffix.
    fn find_group(&self, name: &str, config_type: &str) -> Option<Rc<EntityGroup>> {
        let (_, name) = split_package_qualifier(name);
        let mut group = self.entities.get(&format!("{name}.{config_type}"));
        if group.is_none() && name.contains('.') {
            if let Ok((decoded_name, entity_type)) = entity_name_decode(name) {
                if entity_type == config_type {
                    group = self.entities.get(&format!("{decoded_name}.{config_type}"));
                }
            }
        }
        group.cloned()
    }

    /// Candidate group for a system name; reading it leaves the group unused.
    pub fn system_group(&self, name: &str) -> Option<Rc<EntityGroup>> {
        self.find_group(name, ConfigType::SYSTEM)
    }

    /// Definition a reference names, as its design file declares it.
    ///
    /// `referrer_package` is the package of the design holding the reference; `variant` is the definition
    /// whose `base` is the reference.
    fn select(
        &self,
        name: &str,
        config_type: &str,
        error_kind: ErrorKind,
        referrer_package: Option<&str>,
        variant: Option<&Rc<Config>>,
    ) -> Result<Rc<Config>> {
        let Some(group) = self.find_group(name, config_type) else {
            let available: Vec<&str> = self
                .entities
                .values()
                .filter(|group| group.entity_type == config_type)
                .map(|group| group.name.as_str())
                .collect();
            return Err(Error::new(
                error_kind,
                format!(
                    "{} '{name}' not found. Available {config_type}s: {}",
                    capitalize(config_type),
                    pyfmt::str_list_repr(&available)
                ),
            ));
        };

        let (qualifier, _) = split_package_qualifier(name);
        let entity = self
            .pick(&group, qualifier, referrer_package, variant)
            .map_err(|error| {
                if error.is_validation() {
                    Error::new(error_kind, error.message)
                } else {
                    error
                }
            })?;
        self.record_file(&entity.file_path.to_string_lossy());
        Ok(entity)
    }

    /// The pick of a group for a reference, memoized, with the report of a duplicated name on its first use.
    fn pick(
        &self,
        group: &EntityGroup,
        qualifier: Option<&str>,
        referrer_package: Option<&str>,
        variant: Option<&Rc<Config>>,
    ) -> Result<Rc<Config>> {
        let policy = self.selection_policy();
        let entity = match variant.filter(|_| qualifier.is_none()) {
            Some(variant) => {
                let entity = group.resolve_base(&policy, variant);
                if let Some(entity) = entity.as_ref().filter(|_| group.ambiguous_base()) {
                    self.report_duplicate(group, entity);
                }
                entity
            }
            None => {
                let package = qualifier
                    .map(str::to_string)
                    .or_else(|| self.referrer_scope(group, referrer_package));
                let (entity, first_use) = group.resolve(&policy, package.as_deref())?;
                if first_use && group.is_duplicated() && package.is_none() && !self.declared_by_deployment(group) {
                    self.report_duplicate(group, &entity);
                }
                Some(entity)
            }
        };
        match (entity, variant) {
            (Some(entity), Some(variant)) if Rc::ptr_eq(&entity, variant) => Err(base_is_the_variant(variant)),
            (None, Some(variant)) => Err(base_is_the_variant(variant)),
            (Some(entity), _) => Ok(entity),
            (None, None) => Err(Error::unexpected("no definition is selected")),
        }
    }

    /// Entity a reference names, a variant merged onto its base.
    fn get_entity_with_base(
        &self,
        name: &str,
        config_type: &str,
        error_kind: ErrorKind,
        referrer_package: Option<&str>,
    ) -> Result<Rc<Config>> {
        let entity = self.select(name, config_type, error_kind, referrer_package, None)?;
        if entity.sub_type.as_deref() != Some(ConfigSubType::VARIANT) {
            return Ok(entity);
        }
        if let Some(resolved_entity) = self.resolved_variants.borrow().get(&Rc::as_ptr(&entity)) {
            return Ok(Rc::clone(resolved_entity));
        }

        let base_name = entity.base().unwrap_or_default();
        let base = self.select(
            base_name,
            config_type,
            error_kind,
            entity.package.as_deref(),
            Some(&entity),
        )?;
        if base.sub_type.as_deref() == Some(ConfigSubType::VARIANT) {
            let source = SourceLocation::of(entity.source_map.as_ref(), Some(&entity.file_path), Some("/base"));
            return Err(Error::new(
                error_kind,
                format!(
                    "The base of {} is itself a variant: {} (base {}) at {}. An entity is overridden once; name \
                     the original definition as the base{}",
                    entity.full_name,
                    base.full_name,
                    base.base().unwrap_or("None"),
                    base.file_path.display(),
                    format_source(Some(&source))
                ),
            ));
        }

        // The base stays as declared; the variant is a copy carrying its own identity.
        let mut resolved_entity = (*base).clone();
        resolved_entity.name = entity.name.clone();
        resolved_entity.full_name = entity.full_name.clone();
        resolved_entity.file_path = entity.file_path.clone();
        resolved_entity.package = entity.package.clone();
        resolved_entity.sub_type = entity.sub_type.clone();
        resolved_entity.config = entity.config.clone();

        match &mut resolved_entity {
            Config::Node(node) => NodeVariantResolver.resolve(node, &entity.config)?,
            Config::Module(module) => ModuleVariantResolver.resolve(module, &entity.config)?,
            Config::System(system) => SystemVariantResolver.resolve(system, &entity.config)?,
            Config::EeArchitecture(architecture) => {
                EeArchitectureVariantResolver.resolve(architecture, &entity.config)?
            }
            Config::ParameterSet(_) | Config::Device(_) => {}
        }
        let empty = Value::Map(Map::new());
        let override_config = entity
            .config
            .get("override")
            .filter(|part| part.truthy())
            .unwrap_or(&empty);
        inherit_reference_packages(&mut resolved_entity, &base, override_config, None)?;
        self.base_files.borrow_mut().insert(
            entity.file_path.to_string_lossy().into_owned(),
            base.file_path.to_string_lossy().into_owned(),
        );

        let resolved_entity = Rc::new(resolved_entity);
        self.resolved_variants
            .borrow_mut()
            .insert(Rc::as_ptr(&entity), Rc::clone(&resolved_entity));
        Ok(resolved_entity)
    }

    // Enhanced methods for type-safe entity access

    /// Get a node entity by name; the configuration is a `Config::Node`.
    pub fn get_node(&self, name: &str, referrer_package: Option<&str>) -> Result<Rc<Config>> {
        self.get_entity_with_base(name, ConfigType::NODE, ErrorKind::NodeConfiguration, referrer_package)
    }

    /// Get a module entity by name; the configuration is a `Config::Module`.
    pub fn get_module(&self, name: &str, referrer_package: Option<&str>) -> Result<Rc<Config>> {
        self.get_entity_with_base(
            name,
            ConfigType::MODULE,
            ErrorKind::ModuleConfiguration,
            referrer_package,
        )
    }

    /// Get a parameter set entity by name; the configuration is a `Config::ParameterSet`.
    pub fn get_parameter_set(&self, name: &str, referrer_package: Option<&str>) -> Result<Rc<Config>> {
        self.select(
            name,
            ConfigType::PARAMETER_SET,
            ErrorKind::ParameterConfiguration,
            referrer_package,
            None,
        )
    }

    /// Get a system entity by name, a variant merged onto its base; the configuration is a `Config::System`.
    pub fn get_system(&self, name: &str, referrer_package: Option<&str>) -> Result<Rc<Config>> {
        self.get_entity_with_base(name, ConfigType::SYSTEM, ErrorKind::Validation, referrer_package)
    }

    /// Get an E/E architecture entity by name, a variant merged onto its base; the configuration is a
    /// `Config::EeArchitecture`.
    pub fn get_ee_architecture(&self, name: &str, referrer_package: Option<&str>) -> Result<Rc<Config>> {
        self.get_entity_with_base(
            name,
            ConfigType::EE_ARCHITECTURE,
            ErrorKind::Validation,
            referrer_package,
        )
    }

    /// Get a device entity by name; the configuration is a `Config::Device`.
    pub fn get_device(&self, name: &str) -> Result<Rc<Config>> {
        self.select(name, ConfigType::DEVICE, ErrorKind::Validation, None, None)
    }

    /// Get package path by package name.
    pub fn get_package_path(&self, package_name: &str) -> Option<&str> {
        self.package_paths.get(package_name).map(String::as_str)
    }

    /// Best-effort lookup of a package's *source* directory.
    ///
    /// This is intentionally independent from the install/share path stored in package_paths. It is used to
    /// avoid false negatives during build-time checks, where install/share may not yet contain installed
    /// resources (e.g., config/*.yaml).
    pub fn get_package_source_path(&self, package_name: &str) -> Option<String> {
        if package_name.is_empty() {
            return None;
        }
        if let Some(known) = self.package_source_paths.borrow().get(package_name) {
            return known.clone();
        }

        // Find any design/config yaml that belongs to this package, then walk up to package.xml.
        let mut found = None;
        'files: for (file_path, pkg) in &self.file_package_map {
            if pkg != package_name {
                continue;
            }
            let mut current = path_parent(&ospath::pathlib_str(&ospath::realpath(file_path)));
            loop {
                if ospath::exists(&ospath::join2(&current, "package.xml")) {
                    found = Some(current);
                    break 'files;
                }
                let parent = path_parent(&current);
                if parent == current {
                    break;
                }
                current = parent;
            }
        }

        // A negative result is kept too, to avoid repeated scans.
        self.package_source_paths
            .borrow_mut()
            .insert(package_name.to_string(), found.clone());
        found
    }

    /// Source-tree path of a file under a mapped package directory; None when unmapped or unknown.
    pub fn source_counterpart(&self, path: &str) -> Option<String> {
        let mut canonical = self.canonical_package_paths.borrow_mut();
        let package_paths = canonical.get_or_insert_with(|| {
            self.package_paths
                .iter()
                .filter(|(_, package_path)| !package_path.is_empty())
                .map(|(name, package_path)| (name.clone(), canonical_path(package_path)))
                .collect()
        });
        let target = canonical_path(path);
        let mut owner: Option<(&str, &str)> = None;
        for (package_name, package_path) in package_paths.iter() {
            let longer = owner.map_or(true, |(_, owner_dir)| package_path.len() > owner_dir.len());
            if longer && !package_path.is_empty() && target.starts_with(&format!("{package_path}/")) {
                owner = Some((package_name, package_path));
            }
        }
        let (owner, owner_dir) = owner?;
        let source_dir = self.get_package_source_path(owner).filter(|dir| !dir.is_empty())?;
        Some(ospath::join2(&source_dir, &ospath::relpath(&target, owner_dir)))
    }
}

/// `text.capitalize()` of an entity type: the first letter in upper case.
fn capitalize(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first
            .to_uppercase()
            .chain(characters.flat_map(char::to_lowercase))
            .collect(),
        None => String::new(),
    }
}

fn base_is_the_variant(variant: &Config) -> Box<Error> {
    Error::validation(format!("The base of {} is the variant itself", variant.full_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_taken_apart_as_pathlib_does() {
        assert_eq!(path_parts("/ws/pkg_a"), ["/", "ws", "pkg_a"]);
        assert_eq!(path_parts("a/b"), ["a", "b"]);
        assert_eq!(path_parent("/ws/pkg_a"), "/ws");
        assert_eq!(path_parent("/ws"), "/");
        assert_eq!(path_parent("/"), "/");
        assert_eq!(path_parent("a/b"), "a");
        assert_eq!(path_parent("a"), ".");
        assert_eq!(path_parent("."), ".");
        assert_eq!(capitalize("ee_architecture"), "Ee_architecture");
    }

    #[test]
    fn a_mismatch_hint_lists_the_files() {
        let files = [("/ws/a.node.yaml".to_string(), "0.9.0".to_string(), "0.5.0".to_string())];
        assert_eq!(
            format_mismatch_hint(&files),
            "Note: the following design files use a newer format version than this tool supports.  This may have \
             contributed to the error:\n  /ws/a.node.yaml  (file: 0.9.0, supported: 0.5.0)"
        );
    }
}

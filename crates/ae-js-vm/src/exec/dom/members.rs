//! The members of `NodeList` and `HTMLCollection` objects.
//!
//! Spec: WHATWG DOM §4.8 and §4.9. A live collection scans its tree once per
//! tree version, so a loop over it costs time proportional to its length.

use std::sync::Arc;

use super::{
    COLLECTION_CHILD_NODES, COLLECTION_CHILDREN, COLLECTION_CLASS_NAME, COLLECTION_NAME,
    COLLECTION_ROW_CELLS, COLLECTION_SECTION_ROWS, COLLECTION_SNAPSHOT, COLLECTION_STYLE_SHEETS,
    COLLECTION_TABLE_BODIES, COLLECTION_TABLE_ROWS, COLLECTION_TAG_NAME, COLLECTION_TAG_NAME_NS,
    HTML_NAMESPACE_URI,
};
use crate::cell::JsCell;
use crate::collection_snapshot::{CollectionNames, CollectionSnapshot};
use crate::exec::exec_run::fail_gc;
use crate::exec::{Fail, Interp, PKey, Val, host};
use crate::native::DOM_CACHE_ROOT;
use ae_gc::Gc;

impl<'gc> Interp<'gc> {
    /// Whether a collection cell is host-backed (live) rather than a fixed
    /// `querySelectorAll` snapshot.
    pub(crate) fn dom_collection_is_live(&self, cell: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        Ok(self.scope.get(cell).map_err(fail_gc)?.iter_index() != COLLECTION_SNAPSHOT)
    }

    /// A collection whose members are read from the tree when it is built, kept
    /// for as long as that tree is unchanged.
    ///
    /// Spec: WHATWG HTML §3.1.1 and §4.10. `document.images`, `form.elements`
    /// and the like are read again on every turn of a loop over them. `kind`
    /// tells the getters that share a `scope` apart.
    pub(crate) fn dom_versioned_collection(
        &mut self,
        scope: u64,
        kind: &str,
        build: impl FnOnce(&mut Self) -> Result<Val<'gc>, Fail<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let version = self.dom_scope_version(scope);
        if version == 0 {
            return build(self);
        }
        let key = format!("{kind}:{scope}");
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        let cached = self.get_str(Val::from_cell(cache), &key)?;
        if let Some(cell) = cached.cell
            && let Some(extra) = self.scope.get(cell).map_err(fail_gc)?.extra()
            && extra
                .snapshot()
                .is_some_and(|built| built.version == version)
        {
            return Ok(cached);
        }
        let collection = build(self)?;
        let Some(cell) = collection.cell else {
            return Err(host("DOM collection is not an object"));
        };
        self.dom_store_snapshot(
            cell,
            CollectionSnapshot {
                version,
                members: Arc::default(),
                names: None,
            },
        )?;
        let cache = self
            .scope
            .handle_from_named_root::<JsCell>(DOM_CACHE_ROOT)
            .map_err(fail_gc)?;
        self.def_val(cache, &PKey::Str(key.into()), collection, true, false, true)?;
        Ok(collection)
    }

    /// The collection's members in tree order.
    pub(crate) fn dom_collection_handles(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Arc<[u64]>, Fail<'gc>> {
        if self.dom_collection_is_live(cell)? {
            self.dom_live_members(cell)
        } else {
            self.dom_static_members(cell)
        }
    }

    /// The hidden items array of a static collection.
    fn dom_static_items(&mut self, cell: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        match self
            .scope
            .read_field(cell, |collection| collection.target())
            .map_err(fail_gc)?
        {
            Some(items) => Ok(Val::from_cell(items)),
            None => Err(host("DOM collection lost its items")),
        }
    }

    fn dom_static_members(&mut self, cell: Gc<'gc, JsCell>) -> Result<Arc<[u64]>, Fail<'gc>> {
        let items = self.dom_static_items(cell)?;
        let count = self.dom_collection_member_count(cell)?;
        let mut handles = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
        for index in 0..count {
            let wrapper = self.get_index(items, index)?;
            let Some(wrapper) = wrapper.cell else {
                return Err(host("DOM collection lost a wrapper"));
            };
            handles.push(self.dom_cell_handle(wrapper)?);
        }
        Ok(handles.into())
    }

    /// The scope a live collection was created over.
    fn dom_collection_scope(&self, cell: Gc<'gc, JsCell>) -> Result<u64, Fail<'gc>> {
        self.scope
            .get(cell)
            .map_err(fail_gc)?
            .text()
            .parse::<u64>()
            .map_err(|_| host("DOM collection holds a corrupt scope handle"))
    }

    /// The version of the tree `scope` belongs to; `0` when unknown.
    fn dom_scope_version(&self, scope: u64) -> u64 {
        self.dom_host
            .as_ref()
            .map_or(0, |dom| dom.dom_tree_version(scope))
    }

    /// The members of a live collection at the current tree version.
    fn dom_live_members(&mut self, cell: Gc<'gc, JsCell>) -> Result<Arc<[u64]>, Fail<'gc>> {
        let scope = self.dom_collection_scope(cell)?;
        let version = self.dom_scope_version(scope);
        let object = self.scope.get(cell).map_err(fail_gc)?;
        if let Some(snapshot) = object.extra().and_then(|extra| extra.snapshot())
            && snapshot.version == version
        {
            return Ok(Arc::clone(&snapshot.members));
        }
        let members: Arc<[u64]> = self.dom_query_members(cell, scope)?.into();
        if version != 0 {
            self.dom_store_snapshot(
                cell,
                CollectionSnapshot {
                    version,
                    members: Arc::clone(&members),
                    names: None,
                },
            )?;
        }
        Ok(members)
    }

    fn dom_store_snapshot(
        &mut self,
        cell: Gc<'gc, JsCell>,
        snapshot: CollectionSnapshot,
    ) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(cell, |cell, _| {
                cell.extra_mut().set_snapshot(Some(Box::new(snapshot)));
            })
            .map_err(fail_gc)
    }

    /// Runs the host query a live collection stands for.
    fn dom_query_members(
        &mut self,
        cell: Gc<'gc, JsCell>,
        scope: u64,
    ) -> Result<Vec<u64>, Fail<'gc>> {
        let (source, argument, local_name) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            (
                object.iter_index(),
                object.name().to_owned(),
                object.keys_slice().first().cloned().unwrap_or_default(),
            )
        };
        match source {
            COLLECTION_CHILD_NODES => self.dom_host_call(|host| host.child_nodes(scope)),
            COLLECTION_STYLE_SHEETS => self.dom_host_call(|host| host.style_sheet_owners(scope)),
            COLLECTION_CHILDREN => self.dom_host_call(|host| host.children(scope)),
            COLLECTION_TAG_NAME => {
                self.dom_host_call(|host| host.get_elements_by_tag_name(scope, &argument))
            }
            COLLECTION_CLASS_NAME => {
                self.dom_host_call(|host| host.get_elements_by_class_name(scope, &argument))
            }
            COLLECTION_NAME => {
                self.dom_host_call(|host| host.get_elements_by_name(scope, &argument))
            }
            COLLECTION_TAG_NAME_NS => {
                let namespace = (!argument.is_empty()).then_some(argument.as_str());
                self.dom_host_call(|host| {
                    host.get_elements_by_tag_name_ns(scope, namespace, &local_name)
                })
            }
            COLLECTION_TABLE_BODIES => self.dom_host_call(|host| host.table_bodies(scope)),
            COLLECTION_TABLE_ROWS => self.dom_host_call(|host| host.table_rows(scope)),
            COLLECTION_SECTION_ROWS => self.dom_host_call(|host| host.table_section_rows(scope)),
            COLLECTION_ROW_CELLS => self.dom_host_call(|host| host.table_row_cells(scope)),
            _ => Err(host("DOM collection has an unknown source")),
        }
    }

    /// The supported property names of a live collection at the current tree
    /// version (WHATWG DOM §4.9).
    pub(crate) fn dom_collection_names(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<Arc<CollectionNames>, Fail<'gc>> {
        let members = self.dom_collection_handles(cell)?;
        let scope = self.dom_collection_scope(cell)?;
        let version = self.dom_scope_version(scope);
        let object = self.scope.get(cell).map_err(fail_gc)?;
        if let Some(snapshot) = object.extra().and_then(|extra| extra.snapshot())
            && snapshot.version == version
            && let Some(names) = &snapshot.names
        {
            return Ok(Arc::clone(names));
        }
        let mut names = CollectionNames::default();
        for &member in members.iter() {
            if let Some(id) = self.dom_host_call(|host| host.get_attribute(member, "id"))? {
                names.add_id(id, member);
            }
            let namespace = self.dom_host_call(|host| host.namespace_uri(member))?;
            if namespace.as_deref() == Some(HTML_NAMESPACE_URI)
                && let Some(name) = self.dom_host_call(|host| host.get_attribute(member, "name"))?
            {
                names.add_name(name, member);
            }
        }
        let names = Arc::new(names);
        if version != 0 {
            self.dom_store_snapshot(
                cell,
                CollectionSnapshot {
                    version,
                    members,
                    names: Some(Arc::clone(&names)),
                },
            )?;
        }
        Ok(names)
    }

    /// The member a name refers to; the empty string refers to none.
    pub(crate) fn dom_collection_named_member(
        &mut self,
        cell: Gc<'gc, JsCell>,
        name: &str,
    ) -> Result<Option<u64>, Fail<'gc>> {
        if name.is_empty() {
            return Ok(None);
        }
        if self.dom_collection_is_live(cell)? {
            return Ok(self.dom_collection_names(cell)?.get(name));
        }
        let members = self.dom_static_members(cell)?;
        let mut names = CollectionNames::default();
        for &member in members.iter() {
            if let Some(id) = self.dom_host_call(|host| host.get_attribute(member, "id"))? {
                names.add_id(id, member);
            }
            let namespace = self.dom_host_call(|host| host.namespace_uri(member))?;
            if namespace.as_deref() == Some(HTML_NAMESPACE_URI)
                && let Some(value) =
                    self.dom_host_call(|host| host.get_attribute(member, "name"))?
            {
                names.add_name(value, member);
            }
        }
        Ok(names.get(name))
    }

    /// The number of members the collection currently has.
    pub(crate) fn dom_collection_member_count(
        &mut self,
        cell: Gc<'gc, JsCell>,
    ) -> Result<u32, Fail<'gc>> {
        if self.dom_collection_is_live(cell)? {
            let members = self.dom_live_members(cell)?;
            return Ok(u32::try_from(members.len()).unwrap_or(u32::MAX));
        }
        // A static collection records its size when it is built.
        Ok(self.scope.get(cell).map_err(fail_gc)?.length() as u32)
    }

    /// Whether `index` is a supported property index of the collection.
    pub(crate) fn dom_collection_has_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<bool, Fail<'gc>> {
        Ok(index < self.dom_collection_member_count(cell)?)
    }

    /// The collection's value at `index`, for the indexed property getter and
    /// `item` (WHATWG DOM §4.8/§4.9). An out-of-range index is `None` for the
    /// getter — the ordinary lookup answers `undefined` — and `null` for `item`.
    pub(crate) fn dom_collection_index(
        &mut self,
        cell: Gc<'gc, JsCell>,
        index: u32,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        if self.dom_collection_is_live(cell)? {
            let members = self.dom_live_members(cell)?;
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            return match members.get(index) {
                Some(&member) => Ok(Some(self.dom_collection_member(cell, member)?)),
                None => Ok(None),
            };
        }
        if index >= self.dom_collection_member_count(cell)? {
            return Ok(None);
        }
        let items = self.dom_static_items(cell)?;
        Ok(Some(self.get_index(items, index)?))
    }
}

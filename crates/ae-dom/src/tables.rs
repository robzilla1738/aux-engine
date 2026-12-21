//! HTML table DOM construction, reflection collections, and row/cell APIs.
//!
//! Spec: WHATWG HTML §4.9.1–§4.9.9 (the `table`, `caption`, `thead`, `tbody`,
//! `tfoot`, `tr`, `td`, and `th` elements): `HTMLTableElement` (`caption`,
//! `tHead`, `tFoot`, `tBodies`, `rows`, `createCaption`, `deleteCaption`,
//! `createTHead`, `deleteTHead`, `createTFoot`, `deleteTFoot`, `createTBody`,
//! `insertRow`, `deleteRow`), `HTMLTableSectionElement` (`rows`, `insertRow`,
//! `deleteRow`), `HTMLTableRowElement` (`rowIndex`, `sectionRowIndex`, `cells`,
//! `insertCell`, `deleteCell`), and `HTMLTableCellElement` (`cellIndex`).
//!
//! Tree mutations go through [`Document`]'s public DOM APIs (`create_element`,
//! `insert_before`, `append_child`, `remove_child`), so mutation observers,
//! custom-element reactions, live ranges, and the form/label bookkeeping run
//! exactly as they do for script-inserted nodes. Every collection query reads
//! the live tree; the VM wraps these slices in live `HTMLCollection` cells.

use ae_base::NodeSlot;
use ae_html::Namespace;

use crate::document::{Document, NodeKind};
use crate::error::DomError;

const TABLE: &str = "table";
const CAPTION: &str = "caption";
const THEAD: &str = "thead";
const TBODY: &str = "tbody";
const TFOOT: &str = "tfoot";
const COLGROUP: &str = "colgroup";
const TR: &str = "tr";
const TD: &str = "td";
const TH: &str = "th";

impl Document {
    fn is_html_named_table(&self, node: NodeSlot, name: &str) -> Result<bool, DomError> {
        let index = self.must(node)?;
        Ok(self.columns.kind[index] == NodeKind::Element
            && self.columns.namespace[index] == Some(Namespace::Html)
            && self.columns.local_name[index].as_deref() == Some(name))
    }

    fn require_table(&self, table: NodeSlot) -> Result<(), DomError> {
        if self.is_html_named_table(table, TABLE)? {
            Ok(())
        } else {
            Err(DomError::TypeMismatch)
        }
    }

    fn require_section(&self, section: NodeSlot) -> Result<(), DomError> {
        if self.is_html_named_table(section, THEAD)?
            || self.is_html_named_table(section, TBODY)?
            || self.is_html_named_table(section, TFOOT)?
        {
            Ok(())
        } else {
            Err(DomError::TypeMismatch)
        }
    }

    fn require_row(&self, row: NodeSlot) -> Result<(), DomError> {
        if self.is_html_named_table(row, TR)? {
            Ok(())
        } else {
            Err(DomError::TypeMismatch)
        }
    }

    fn require_cell(&self, cell: NodeSlot) -> Result<(), DomError> {
        if self.is_html_named_table(cell, TD)? || self.is_html_named_table(cell, TH)? {
            Ok(())
        } else {
            Err(DomError::TypeMismatch)
        }
    }

    /// First HTML element child of `parent` named `name`.
    fn first_html_child(&self, parent: NodeSlot, name: &str) -> Result<Option<NodeSlot>, DomError> {
        for child in self.children(parent) {
            if self.is_html_named_table(child, name)? {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }

    /// Direct HTML `tr` children of a table section (WHATWG HTML §4.9.5–§4.9.7).
    fn direct_rows(&self, section: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        let mut rows = Vec::new();
        for child in self.children(section) {
            if self.is_html_named_table(child, TR)? {
                rows.push(child);
            }
        }
        Ok(rows)
    }

    /// Direct HTML `td`/`th` children of a row (WHATWG HTML §4.9.8).
    fn direct_cells(&self, row: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        let mut cells = Vec::new();
        for child in self.children(row) {
            if self.is_html_named_table(child, TD)? || self.is_html_named_table(child, TH)? {
                cells.push(child);
            }
        }
        Ok(cells)
    }

    /// The first HTML `caption` element child of `table`.
    ///
    /// Spec: WHATWG HTML §4.9.1 `HTMLTableElement.caption`; the caption may be
    /// preceded by whitespace or other children (the element-children view
    /// ignores text nodes, and a foreign-namespace caption does not match).
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] when `table` is not an HTML `table`, or
    /// [`DomError::InvalidNode`] for a stale slot.
    pub fn table_caption(&self, table: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        self.require_table(table)?;
        self.first_html_child(table, CAPTION)
    }

    /// `HTMLTableElement.caption` setter.
    ///
    /// Spec: WHATWG HTML §4.9.1. A `None` value removes the first caption
    /// element child. A caption value is moved to be the table's first child
    /// (after removing any existing caption child); a non-caption is a
    /// `TypeMismatch` and inserting an ancestor of the table is a hierarchy
    /// error from the underlying pre-insert check.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`], [`DomError::HierarchyRequest`], or
    /// [`DomError::InvalidNode`].
    pub fn set_table_caption(
        &mut self,
        table: NodeSlot,
        caption: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        self.require_table(table)?;
        let current = self.table_caption(table)?;
        let Some(caption) = caption else {
            if let Some(current) = current {
                self.remove_child(table, current)?;
            }
            return Ok(());
        };
        if !self.is_html_named_table(caption, CAPTION)? {
            return Err(DomError::TypeMismatch);
        }
        if let Some(current) = current
            && current != caption
        {
            self.remove_child(table, current)?;
        }
        let first = self.first_child(table)?;
        match first {
            Some(first) if first != caption => {
                self.insert_before(table, caption, first)?;
            }
            Some(_) => {}
            None => {
                self.append_child(table, caption)?;
            }
        }
        Ok(())
    }

    /// `HTMLTableElement.prototype.createCaption()`.
    ///
    /// Spec: WHATWG HTML §4.9.1. Returns the existing caption element child or
    /// creates an HTML-namespace `caption` element as the table's first child.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn create_table_caption(&mut self, table: NodeSlot) -> Result<NodeSlot, DomError> {
        self.require_table(table)?;
        if let Some(caption) = self.table_caption(table)? {
            return Ok(caption);
        }
        let caption = self.create_element(CAPTION)?;
        match self.first_child(table)? {
            Some(first) => {
                self.insert_before(table, caption, first)?;
            }
            None => {
                self.append_child(table, caption)?;
            }
        }
        Ok(caption)
    }

    /// `HTMLTableElement.prototype.deleteCaption()`.
    ///
    /// Spec: WHATWG HTML §4.9.1. Removes only the first HTML caption element
    /// child; a foreign-namespace caption is left untouched.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn delete_table_caption(&mut self, table: NodeSlot) -> Result<(), DomError> {
        self.require_table(table)?;
        if let Some(caption) = self.table_caption(table)? {
            self.remove_child(table, caption)?;
        }
        Ok(())
    }

    /// `HTMLTableElement.tHead` getter.
    ///
    /// Spec: WHATWG HTML §4.9.1 (first `thead` element child).
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn table_head(&self, table: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        self.require_table(table)?;
        self.first_html_child(table, THEAD)
    }

    /// The insertion reference for a newly created or assigned `thead`: the
    /// first element child that is not a `caption` or `colgroup` element.
    fn table_head_reference(&self, table: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        for child in self.children(table) {
            if !self.is_html_named_table(child, CAPTION)?
                && !self.is_html_named_table(child, COLGROUP)?
            {
                return Ok(Some(child));
            }
        }
        Ok(None)
    }

    /// `HTMLTableElement.tHead` setter.
    ///
    /// Spec: WHATWG HTML §4.9.1. `None` removes the first `thead` element
    /// child. A non-`thead` `HTMLTableSectionElement` (for example a `tbody`)
    /// throws `HierarchyRequestError`; a non-section value is a `TypeError` at
    /// the Web IDL boundary. The assigned `thead` is placed before the first
    /// element child that is not `caption`/`colgroup`.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`], [`DomError::HierarchyRequest`], or
    /// [`DomError::InvalidNode`].
    pub fn set_table_head(
        &mut self,
        table: NodeSlot,
        value: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        self.require_table(table)?;
        let current = self.table_head(table)?;
        let Some(value) = value else {
            if let Some(current) = current {
                self.remove_child(table, current)?;
            }
            return Ok(());
        };
        if !self.is_html_named_table(value, THEAD)? {
            if self.require_section(value).is_ok() {
                return Err(DomError::HierarchyRequest);
            }
            return Err(DomError::TypeMismatch);
        }
        if current == Some(value) {
            return Ok(());
        }
        if let Some(current) = current {
            self.remove_child(table, current)?;
        }
        match self.table_head_reference(table)? {
            Some(reference) => {
                self.insert_before(table, value, reference)?;
            }
            None => {
                self.append_child(table, value)?;
            }
        }
        Ok(())
    }

    /// `HTMLTableElement.prototype.createTHead()`.
    ///
    /// Spec: WHATWG HTML §4.9.1. Creates an HTML `thead` if none exists and
    /// inserts it before the first element child that is not `caption` or
    /// `colgroup`, else appends it.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn create_table_head(&mut self, table: NodeSlot) -> Result<NodeSlot, DomError> {
        self.require_table(table)?;
        if let Some(head) = self.table_head(table)? {
            return Ok(head);
        }
        let head = self.create_element(THEAD)?;
        match self.table_head_reference(table)? {
            Some(reference) => {
                self.insert_before(table, head, reference)?;
            }
            None => {
                self.append_child(table, head)?;
            }
        }
        Ok(head)
    }

    /// `HTMLTableElement.prototype.deleteTHead()`.
    ///
    /// Spec: WHATWG HTML §4.9.1. Removes the first HTML `thead` child.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn delete_table_head(&mut self, table: NodeSlot) -> Result<(), DomError> {
        self.require_table(table)?;
        if let Some(head) = self.table_head(table)? {
            self.remove_child(table, head)?;
        }
        Ok(())
    }

    /// `HTMLTableElement.tFoot` getter.
    ///
    /// Spec: WHATWG HTML §4.9.1 (first `tfoot` element child).
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn table_foot(&self, table: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        self.require_table(table)?;
        self.first_html_child(table, TFOOT)
    }

    /// `HTMLTableElement.tFoot` setter.
    ///
    /// Spec: WHATWG HTML §4.9.1. `None` removes the first `tfoot` element
    /// child; a non-`tfoot` section throws `HierarchyRequestError`; a valid
    /// `tfoot` is appended to the table after removing any existing one.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`], [`DomError::HierarchyRequest`], or
    /// [`DomError::InvalidNode`].
    pub fn set_table_foot(
        &mut self,
        table: NodeSlot,
        value: Option<NodeSlot>,
    ) -> Result<(), DomError> {
        self.require_table(table)?;
        let current = self.table_foot(table)?;
        let Some(value) = value else {
            if let Some(current) = current {
                self.remove_child(table, current)?;
            }
            return Ok(());
        };
        if !self.is_html_named_table(value, TFOOT)? {
            if self.require_section(value).is_ok() {
                return Err(DomError::HierarchyRequest);
            }
            return Err(DomError::TypeMismatch);
        }
        if current == Some(value) {
            return Ok(());
        }
        if let Some(current) = current {
            self.remove_child(table, current)?;
        }
        self.append_child(table, value)?;
        Ok(())
    }

    /// `HTMLTableElement.prototype.createTFoot()`.
    ///
    /// Spec: WHATWG HTML §4.9.1. Returns the existing `tfoot` child or creates
    /// one and appends it to the table.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn create_table_foot(&mut self, table: NodeSlot) -> Result<NodeSlot, DomError> {
        self.require_table(table)?;
        if let Some(foot) = self.table_foot(table)? {
            return Ok(foot);
        }
        let foot = self.create_element(TFOOT)?;
        self.append_child(table, foot)?;
        Ok(foot)
    }

    /// `HTMLTableElement.prototype.deleteTFoot()`.
    ///
    /// Spec: WHATWG HTML §4.9.1. Removes the first HTML `tfoot` child.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn delete_table_foot(&mut self, table: NodeSlot) -> Result<(), DomError> {
        self.require_table(table)?;
        if let Some(foot) = self.table_foot(table)? {
            self.remove_child(table, foot)?;
        }
        Ok(())
    }

    /// `HTMLTableElement.prototype.createTBody()`.
    ///
    /// Spec: WHATWG HTML §4.9.1. Creates an HTML `tbody`; if the table has a
    /// direct `tbody` element child, the new body is inserted immediately after
    /// the last one, otherwise it is appended to the table.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn create_table_body(&mut self, table: NodeSlot) -> Result<NodeSlot, DomError> {
        self.require_table(table)?;
        let last_body = {
            let mut found = None;
            for child in self.children(table) {
                if self.is_html_named_table(child, TBODY)? {
                    found = Some(child);
                }
            }
            found
        };
        let body = self.create_element(TBODY)?;
        match last_body {
            Some(last) => match self.next_sibling(last)? {
                Some(next) => {
                    self.insert_before(table, body, next)?;
                }
                None => {
                    self.append_child(table, body)?;
                }
            },
            None => {
                self.append_child(table, body)?;
            }
        }
        Ok(body)
    }

    /// `HTMLTableElement.tBodies`: direct HTML `tbody` element children.
    ///
    /// Spec: WHATWG HTML §4.9.1.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn table_bodies(&self, table: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        self.require_table(table)?;
        let mut bodies = Vec::new();
        for child in self.children(table) {
            if self.is_html_named_table(child, TBODY)? {
                bodies.push(child);
            }
        }
        Ok(bodies)
    }

    /// `HTMLTableElement.rows`: the table's rows in the spec's collection
    /// order.
    ///
    /// Spec: WHATWG HTML §4.9.1 ("the table element's rows"). Rows of direct
    /// `thead` element children come first in tree order, then rows that are
    /// direct children of the table or of direct `tbody` element children in
    /// tree order, then rows of direct `tfoot` element children in tree order.
    /// Foreign-namespace elements, rows nested inside other containers, and
    /// rows of nested tables are excluded.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn table_rows(&self, table: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        self.require_table(table)?;
        let children = self.children(table);
        let mut rows = Vec::new();
        for &child in &children {
            if self.is_html_named_table(child, THEAD)? {
                rows.extend(self.direct_rows(child)?);
            }
        }
        for &child in &children {
            if self.is_html_named_table(child, TR)? {
                rows.push(child);
            } else if self.is_html_named_table(child, TBODY)? {
                rows.extend(self.direct_rows(child)?);
            }
        }
        for &child in &children {
            if self.is_html_named_table(child, TFOOT)? {
                rows.extend(self.direct_rows(child)?);
            }
        }
        Ok(rows)
    }

    /// `HTMLTableSectionElement.rows`: direct HTML `tr` element children.
    ///
    /// Spec: WHATWG HTML §4.9.5–§4.9.7.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn table_section_rows(&self, section: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        self.require_section(section)?;
        self.direct_rows(section)
    }

    /// `HTMLTableRowElement.cells`: direct HTML `td`/`th` element children.
    ///
    /// Spec: WHATWG HTML §4.9.8.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn table_row_cells(&self, row: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        self.require_row(row)?;
        self.direct_cells(row)
    }

    /// `HTMLTableElement.prototype.insertRow(index)`.
    ///
    /// Spec: WHATWG HTML §4.9.1. `index` is the already-converted Web IDL
    /// `long` (including the `-1` default). Out-of-range indices throw
    /// `IndexSizeError`. When `-1` or `rows.length` is requested, the row is
    /// appended to the parent of the last existing row; an empty table gets a
    /// new `tbody` appended first.
    ///
    /// # Errors
    /// [`DomError::IndexSize`], [`DomError::TypeMismatch`], or
    /// [`DomError::InvalidNode`].
    pub fn table_insert_row(&mut self, table: NodeSlot, index: i32) -> Result<NodeSlot, DomError> {
        self.require_table(table)?;
        let rows = self.table_rows(table)?;
        let len = i32::try_from(rows.len()).unwrap_or(i32::MAX);
        if index < -1 || index > len {
            return Err(DomError::IndexSize);
        }
        let row = self.create_element(TR)?;
        if index == -1 || index == len {
            if let Some(last) = rows.last().copied() {
                let parent = self.parent(last)?.ok_or(DomError::InvalidNode)?;
                self.append_child(parent, row)?;
            } else {
                let body = self.create_element(TBODY)?;
                self.append_child(table, body)?;
                self.append_child(body, row)?;
            }
        } else {
            let reference = rows[usize::try_from(index).unwrap_or(0)];
            let parent = self.parent(reference)?.ok_or(DomError::InvalidNode)?;
            self.insert_before(parent, row, reference)?;
        }
        Ok(row)
    }

    /// `HTMLTableElement.prototype.deleteRow(index)`.
    ///
    /// Spec: WHATWG HTML §4.9.1. `-1` deletes the last row and is a no-op on
    /// an empty table; other out-of-range indices throw `IndexSizeError`.
    ///
    /// # Errors
    /// [`DomError::IndexSize`], [`DomError::TypeMismatch`], or
    /// [`DomError::InvalidNode`].
    pub fn table_delete_row(&mut self, table: NodeSlot, index: i32) -> Result<(), DomError> {
        self.require_table(table)?;
        let rows = self.table_rows(table)?;
        let len = i32::try_from(rows.len()).unwrap_or(i32::MAX);
        if index < -1 || index >= len {
            return Err(DomError::IndexSize);
        }
        let target = if index == -1 {
            if rows.is_empty() {
                return Ok(());
            }
            rows[rows.len() - 1]
        } else {
            rows[usize::try_from(index).unwrap_or(0)]
        };
        let parent = self.parent(target)?.ok_or(DomError::InvalidNode)?;
        self.remove_child(parent, target)?;
        Ok(())
    }

    /// `HTMLTableSectionElement.prototype.insertRow(index)`.
    ///
    /// Spec: WHATWG HTML §4.9.5–§4.9.7.
    ///
    /// # Errors
    /// [`DomError::IndexSize`], [`DomError::TypeMismatch`], or
    /// [`DomError::InvalidNode`].
    pub fn table_section_insert_row(
        &mut self,
        section: NodeSlot,
        index: i32,
    ) -> Result<NodeSlot, DomError> {
        self.require_section(section)?;
        let rows = self.direct_rows(section)?;
        let len = i32::try_from(rows.len()).unwrap_or(i32::MAX);
        if index < -1 || index > len {
            return Err(DomError::IndexSize);
        }
        let row = self.create_element(TR)?;
        if index == -1 || index == len {
            self.append_child(section, row)?;
        } else {
            let reference = rows[usize::try_from(index).unwrap_or(0)];
            self.insert_before(section, row, reference)?;
        }
        Ok(row)
    }

    /// `HTMLTableSectionElement.prototype.deleteRow(index)`.
    ///
    /// Spec: WHATWG HTML §4.9.5–§4.9.7.
    ///
    /// # Errors
    /// [`DomError::IndexSize`], [`DomError::TypeMismatch`], or
    /// [`DomError::InvalidNode`].
    pub fn table_section_delete_row(
        &mut self,
        section: NodeSlot,
        index: i32,
    ) -> Result<(), DomError> {
        self.require_section(section)?;
        let rows = self.direct_rows(section)?;
        let len = i32::try_from(rows.len()).unwrap_or(i32::MAX);
        if index < -1 || index >= len {
            return Err(DomError::IndexSize);
        }
        let target = if index == -1 {
            if rows.is_empty() {
                return Ok(());
            }
            rows[rows.len() - 1]
        } else {
            rows[usize::try_from(index).unwrap_or(0)]
        };
        self.remove_child(section, target)?;
        Ok(())
    }

    /// `HTMLTableRowElement.prototype.insertCell(index)`.
    ///
    /// Spec: WHATWG HTML §4.9.8. Creates an HTML `td` element.
    ///
    /// # Errors
    /// [`DomError::IndexSize`], [`DomError::TypeMismatch`], or
    /// [`DomError::InvalidNode`].
    pub fn table_row_insert_cell(
        &mut self,
        row: NodeSlot,
        index: i32,
    ) -> Result<NodeSlot, DomError> {
        self.require_row(row)?;
        let cells = self.direct_cells(row)?;
        let len = i32::try_from(cells.len()).unwrap_or(i32::MAX);
        if index < -1 || index > len {
            return Err(DomError::IndexSize);
        }
        let cell = self.create_element(TD)?;
        if index == -1 || index == len {
            self.append_child(row, cell)?;
        } else {
            let reference = cells[usize::try_from(index).unwrap_or(0)];
            self.insert_before(row, cell, reference)?;
        }
        Ok(cell)
    }

    /// `HTMLTableRowElement.prototype.deleteCell(index)`.
    ///
    /// Spec: WHATWG HTML §4.9.8.
    ///
    /// # Errors
    /// [`DomError::IndexSize`], [`DomError::TypeMismatch`], or
    /// [`DomError::InvalidNode`].
    pub fn table_row_delete_cell(&mut self, row: NodeSlot, index: i32) -> Result<(), DomError> {
        self.require_row(row)?;
        let cells = self.direct_cells(row)?;
        let len = i32::try_from(cells.len()).unwrap_or(i32::MAX);
        if index < -1 || index >= len {
            return Err(DomError::IndexSize);
        }
        let target = if index == -1 {
            if cells.is_empty() {
                return Ok(());
            }
            cells[cells.len() - 1]
        } else {
            cells[usize::try_from(index).unwrap_or(0)]
        };
        self.remove_child(row, target)?;
        Ok(())
    }

    /// Whether `row`'s parent is one of the HTML table containers allowed for
    /// `rowIndex`/`sectionRowIndex`: `table`, `thead`, `tbody`, or `tfoot`.
    fn row_section_parent(&self, row: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let Some(parent) = self.parent(row)? else {
            return Ok(None);
        };
        if self.is_html_named_table(parent, TABLE)?
            || self.is_html_named_table(parent, THEAD)?
            || self.is_html_named_table(parent, TBODY)?
            || self.is_html_named_table(parent, TFOOT)?
        {
            Ok(Some(parent))
        } else {
            Ok(None)
        }
    }

    /// `HTMLTableRowElement.rowIndex`: the row's position in its table's
    /// `rows` collection, or `-1`.
    ///
    /// Spec: WHATWG HTML §4.9.8. A row whose parent is not an HTML `table`,
    /// `thead`, `tbody`, or `tfoot` returns `-1`; otherwise the nearest HTML
    /// `table` ancestor's `rows` collection is searched, so nested tables are
    /// scoped to the inner table and a row in a foreign-namespace table returns
    /// `-1`.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn table_row_index(&self, row: NodeSlot) -> Result<i32, DomError> {
        self.require_row(row)?;
        let Some(parent) = self.row_section_parent(row)? else {
            return Ok(-1);
        };
        let mut cursor = if self.is_html_named_table(parent, TABLE)? {
            Some(parent)
        } else {
            self.parent(parent)?
        };
        let limit = self.columns.kind.len().saturating_add(1);
        let mut steps = 0usize;
        while let Some(candidate) = cursor {
            if self.is_html_named_table(candidate, TABLE)? {
                let rows = self.table_rows(candidate)?;
                return Ok(rows
                    .iter()
                    .position(|candidate| *candidate == row)
                    .and_then(|index| i32::try_from(index).ok())
                    .unwrap_or(-1));
            }
            steps += 1;
            if steps > limit {
                break;
            }
            cursor = self.parent(candidate)?;
        }
        Ok(-1)
    }

    /// `HTMLTableRowElement.sectionRowIndex`: the row's index among its
    /// parent's direct HTML `tr` children, or `-1` when the parent is not an
    /// HTML table/table-section element.
    ///
    /// Spec: WHATWG HTML §4.9.8.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn table_row_section_index(&self, row: NodeSlot) -> Result<i32, DomError> {
        self.require_row(row)?;
        let Some(parent) = self.row_section_parent(row)? else {
            return Ok(-1);
        };
        let rows = self.direct_rows(parent)?;
        Ok(rows
            .iter()
            .position(|candidate| *candidate == row)
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or(-1))
    }

    /// `HTMLTableCellElement.cellIndex`: the cell's index in its parent row's
    /// `cells` collection, or `-1` when the parent is not an HTML `tr`.
    ///
    /// Spec: WHATWG HTML §4.9.9.
    ///
    /// # Errors
    /// [`DomError::TypeMismatch`] or [`DomError::InvalidNode`].
    pub fn table_cell_index(&self, cell: NodeSlot) -> Result<i32, DomError> {
        self.require_cell(cell)?;
        let Some(parent) = self.parent(cell)? else {
            return Ok(-1);
        };
        if !self.is_html_named_table(parent, TR)? {
            return Ok(-1);
        }
        let cells = self.direct_cells(parent)?;
        Ok(cells
            .iter()
            .position(|candidate| *candidate == cell)
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or(-1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(doc: &mut Document, parent: NodeSlot, value: &str) -> Result<NodeSlot, DomError> {
        let node = doc.create_text(value)?;
        doc.append_child(parent, node)?;
        Ok(node)
    }

    #[test]
    fn table_caption_create_replace_and_delete() -> Result<(), DomError> {
        let mut doc = Document::new()?;
        let table = doc.create_element("table")?;
        doc.append_child(doc.root(), table)?;
        let leading = text(&mut doc, table, "\n")?;
        let foreign = doc.create_element_ns_uri(Some("x"), "caption")?;
        doc.append_child(table, foreign)?;

        let created = doc.create_table_caption(table)?;
        assert_eq!(doc.table_caption(table)?, Some(created));
        assert_eq!(doc.first_child(table)?, Some(created));
        assert_eq!(doc.next_sibling(created)?, Some(leading));
        assert_eq!(doc.next_sibling(leading)?, Some(foreign));

        // Setting null removes only the first HTML caption.
        doc.set_table_caption(table, None)?;
        assert_eq!(doc.table_caption(table)?, None);
        assert_eq!(doc.parent(foreign)?, Some(table));
        assert_eq!(doc.delete_table_caption(table), Ok(()));
        assert_eq!(doc.parent(foreign)?, Some(table));

        let replacement = doc.create_element("caption")?;
        doc.set_table_caption(table, Some(replacement))?;
        assert_eq!(doc.table_caption(table)?, Some(replacement));
        assert_eq!(doc.first_child(table)?, Some(replacement));

        // A table cannot be inserted into its own descendant.
        let nested_table = doc.create_element("table")?;
        doc.append_child(replacement, nested_table)?;
        let outer_caption = doc.create_element("caption")?;
        doc.append_child(nested_table, outer_caption)?;
        assert_eq!(
            doc.set_table_caption(nested_table, Some(replacement)),
            Err(DomError::HierarchyRequest)
        );

        let div = doc.create_element("div")?;
        assert_eq!(
            doc.set_table_caption(table, Some(div)),
            Err(DomError::TypeMismatch)
        );
        Ok(())
    }

    #[test]
    fn table_sections_follow_creation_and_assignment_order() -> Result<(), DomError> {
        let mut doc = Document::new()?;
        let table = doc.create_element("table")?;
        doc.append_child(doc.root(), table)?;
        let caption = doc.create_element("caption")?;
        doc.append_child(table, caption)?;

        let head = doc.create_table_head(table)?;
        assert_eq!(doc.table_head(table)?, Some(head));
        assert_eq!(doc.previous_sibling(head)?, Some(caption));
        let body = doc.create_element("tbody")?;
        doc.append_child(table, body)?;

        doc.delete_table_head(table)?;
        assert_eq!(doc.table_head(table)?, None);
        let recreated = doc.create_table_head(table)?;
        assert_eq!(doc.previous_sibling(recreated)?, Some(caption));
        assert_eq!(doc.next_sibling(recreated)?, Some(body));

        let wrong_section = doc.create_element("tbody")?;
        assert_eq!(
            doc.set_table_head(table, Some(wrong_section)),
            Err(DomError::HierarchyRequest)
        );
        let div = doc.create_element("div")?;
        assert_eq!(
            doc.set_table_head(table, Some(div)),
            Err(DomError::TypeMismatch)
        );

        let foot = doc.create_table_foot(table)?;
        assert_eq!(doc.table_foot(table)?, Some(foot));
        assert_eq!(doc.next_sibling(foot)?, None);
        let wrong_foot = doc.create_element("thead")?;
        assert_eq!(
            doc.set_table_foot(table, Some(wrong_foot)),
            Err(DomError::HierarchyRequest)
        );

        // createTBody inserts after the last direct tbody child.
        let after = doc.create_element("tfoot")?;
        doc.append_child(table, after)?;
        let created = doc.create_table_body(table)?;
        assert_eq!(doc.next_sibling(body)?, Some(created));
        assert_eq!(doc.next_sibling(created)?, Some(foot));
        assert_eq!(doc.next_sibling(foot)?, Some(after));

        // Foreign-namespace tbody does not count and does not move insertion to
        // before it when a real tbody already precedes it.
        let foreign = doc.create_element_ns_uri(Some("x"), "tbody")?;
        doc.append_child(table, foreign)?;
        let created2 = doc.create_table_body(table)?;
        assert_eq!(doc.next_sibling(created)?, Some(created2));
        assert_eq!(doc.next_sibling(created2)?, Some(foot));
        Ok(())
    }

    #[test]
    fn table_rows_order_and_live_mutations() -> Result<(), DomError> {
        let mut doc = Document::new()?;
        let table = doc.create_element("table")?;
        doc.append_child(doc.root(), table)?;
        let head = doc.create_element("thead")?;
        doc.append_child(table, head)?;
        let foot = doc.create_element("tfoot")?;
        doc.append_child(table, foot)?;
        let body = doc.create_element("tbody")?;
        doc.append_child(table, body)?;

        let head_row = doc.create_element("tr")?;
        doc.append_child(head, head_row)?;
        let foot_row = doc.create_element("tr")?;
        doc.append_child(foot, foot_row)?;
        let orphan = doc.create_element("tr")?;
        doc.insert_before(table, orphan, body)?;
        let body_row = doc.create_element("tr")?;
        doc.append_child(body, body_row)?;
        let ignored = doc.create_element("div")?;
        doc.append_child(table, ignored)?;
        let nested = doc.create_element("tr")?;
        doc.append_child(ignored, nested)?;
        let foreign_row = doc.create_element_ns_uri(Some("x"), "tr")?;
        doc.append_child(body, foreign_row)?;

        assert_eq!(
            doc.table_rows(table)?,
            vec![head_row, orphan, body_row, foot_row]
        );
        assert_eq!(doc.table_section_rows(head)?, vec![head_row]);
        assert_eq!(doc.table_section_rows(body)?, vec![body_row]);
        assert_eq!(doc.table_bodies(table)?, vec![body]);

        // Moving a row between sections is observed immediately.
        doc.remove_child(foot, foot_row)?;
        doc.append_child(body, foot_row)?;
        assert_eq!(
            doc.table_rows(table)?,
            vec![head_row, orphan, body_row, foot_row]
        );
        doc.remove_child(table, body)?;
        assert_eq!(doc.table_rows(table)?, vec![head_row, orphan]);
        Ok(())
    }

    #[test]
    fn table_row_and_cell_algorithms_report_errors_and_indices() -> Result<(), DomError> {
        let mut doc = Document::new()?;
        let table = doc.create_element("table")?;
        doc.append_child(doc.root(), table)?;

        let row = doc.table_insert_row(table, -1)?;
        let body = doc.parent(row)?.ok_or(DomError::InvalidNode)?;
        assert_eq!(doc.element_local_name(body)?, "tbody");
        assert_eq!(doc.parent(body)?, Some(table));
        assert_eq!(doc.element_local_name(row)?, "tr");

        let first_cell = doc.table_row_insert_cell(row, -1)?;
        let second_cell = doc.table_row_insert_cell(row, 0)?;
        assert_eq!(doc.table_row_cells(row)?, vec![second_cell, first_cell]);
        assert_eq!(doc.table_cell_index(second_cell)?, 0);
        assert_eq!(doc.table_cell_index(first_cell)?, 1);
        assert_eq!(doc.table_row_index(row)?, 0);
        assert_eq!(doc.table_row_section_index(row)?, 0);

        assert_eq!(doc.table_insert_row(table, 2), Err(DomError::IndexSize));
        assert_eq!(doc.table_insert_row(table, -2), Err(DomError::IndexSize));
        assert_eq!(doc.table_row_insert_cell(row, 3), Err(DomError::IndexSize));
        assert_eq!(doc.table_row_delete_cell(row, 2), Err(DomError::IndexSize));
        assert_eq!(doc.table_delete_row(table, 1), Err(DomError::IndexSize));

        doc.table_row_delete_cell(row, -1)?;
        assert_eq!(doc.table_row_cells(row)?, vec![second_cell]);
        doc.table_row_delete_cell(row, -1)?;
        assert_eq!(doc.table_row_cells(row)?, Vec::<NodeSlot>::new());
        assert_eq!(doc.table_row_delete_cell(row, -1), Ok(()));
        assert_eq!(doc.table_row_delete_cell(row, 0), Err(DomError::IndexSize));

        let inserted = doc.table_section_insert_row(body, 0)?;
        assert_eq!(doc.table_section_rows(body)?, vec![inserted, row]);
        assert_eq!(doc.table_row_index(row)?, 1);
        assert_eq!(doc.table_row_section_index(row)?, 1);
        doc.table_section_delete_row(body, -1)?;
        assert_eq!(doc.table_section_rows(body)?, vec![inserted]);
        assert_eq!(doc.table_section_delete_row(body, -1), Ok(()));
        assert_eq!(doc.table_section_delete_row(body, -1), Ok(()));
        assert_eq!(
            doc.table_section_delete_row(body, 0),
            Err(DomError::IndexSize)
        );

        // A detached row and a row parented by a non-table element report -1.
        let detached = doc.create_element("tr")?;
        assert_eq!(doc.table_row_index(detached)?, -1);
        assert_eq!(doc.table_row_section_index(detached)?, -1);
        let td = doc.create_element("td")?;
        assert_eq!(doc.table_cell_index(td)?, -1);
        let div = doc.create_element("div")?;
        doc.append_child(table, div)?;
        let orphan = doc.create_element("tr")?;
        doc.append_child(div, orphan)?;
        assert_eq!(doc.table_row_index(orphan)?, -1);
        assert_eq!(doc.table_row_section_index(orphan)?, -1);
        Ok(())
    }
}

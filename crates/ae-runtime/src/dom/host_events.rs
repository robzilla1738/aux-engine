use super::{
    AnimationLayoutImpact, ClientRect, Document, DomError, DomHost, DomHostError,
    MutationObserverInit, MutationRecord, MutationRecordKind, Range, RuntimeDomHost,
    SelectionPoint, convert_canvas_blend, convert_canvas_commands, convert_canvas_paint,
    dom_host_error, element_child, hit_test, mix_revision, pack, pack_in, slot_of, stylesheets,
    svg, unpack,
};

impl RuntimeDomHost {
    pub(super) fn dh_select_all_children(&mut self, node: u64) -> Result<(), DomHostError> {
        let (index, _) = unpack(node);
        let slot = slot_of(node);
        let id = match self.selection_live {
            Some((owner, id, _)) if owner == index => id,
            _ => {
                self.release_selection()?;
                let id = self.with_at_no_layout(index, |document| {
                    let root = document.root();
                    document.create_range(root, 0, root, 0)
                })?;
                let handle = self.register_range(index, id);
                self.selection_live = Some((index, id, handle));
                id
            }
        };
        self.with_at_no_layout(index, |document| {
            document.range_select_node_contents(id, slot)
        })?;
        self.selection_backwards = false;
        self.mirror_primary_selection_from_live()?;
        Ok(())
    }
    pub(super) fn dh_delete_selection_contents(&mut self) -> Result<(), DomHostError> {
        let Some((index, id, _)) = self.selection_live else {
            return Ok(());
        };
        self.with_at_no_layout(index, |document| document.range_delete_contents(id))?;
        self.mirror_primary_selection_from_live()?;
        if index == 0 {
            self.style.mark_dirty();
        }
        Ok(())
    }
    pub(super) fn dh_selection_string(&mut self) -> Result<String, DomHostError> {
        let Some((index, id, _)) = self.selection_live else {
            return Ok(String::new());
        };
        self.read_at(index, |document| {
            let range = document.range(id)?;
            range.extract(document)
        })
    }
    pub(super) fn dh_canvas_fill_rect(
        &mut self,
        element: u64,
        fill: ae_js_vm::CanvasFill,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        let color_space = if fill.display_p3 {
            ae_dom::CanvasColorSpace::DisplayP3
        } else {
            ae_dom::CanvasColorSpace::Srgb
        };
        self.with_canvas_at(index, |document| {
            document.fill_canvas_rect(
                slot,
                ae_dom::CanvasFill {
                    bitmap_width: fill.bitmap_width,
                    bitmap_height: fill.bitmap_height,
                    color_space,
                    x: fill.x,
                    y: fill.y,
                    width: fill.width,
                    height: fill.height,
                    color: fill.color,
                },
            )
        })
    }
    pub(super) fn dh_canvas_clear(&mut self, element: u64) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        self.with_canvas_at(index, |document| document.clear_canvas(slot))
    }
    pub(super) fn dh_canvas_put_pixels(
        &mut self,
        element: u64,
        put: ae_js_vm::CanvasPut<'_>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        let color_space = if put.display_p3 {
            ae_dom::CanvasColorSpace::DisplayP3
        } else {
            ae_dom::CanvasColorSpace::Srgb
        };
        self.with_canvas_at(index, |document| {
            document.put_canvas_pixels(
                slot,
                ae_dom::CanvasPutPixels {
                    bitmap_width: put.bitmap_width,
                    bitmap_height: put.bitmap_height,
                    color_space,
                    dx: put.dx,
                    dy: put.dy,
                    width: put.width,
                    height: put.height,
                    rgba: put.rgba,
                },
            )
        })
    }
    pub(super) fn dh_canvas_fill_path(
        &mut self,
        element: u64,
        paint: &ae_js_vm::CanvasPathPaint<'_>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        let commands = convert_canvas_commands(paint.commands);
        let dom_paint = convert_canvas_paint(paint, &commands);
        self.with_canvas_at(index, |document| {
            document.fill_canvas_path(slot, &dom_paint)
        })
    }
    pub(super) fn dh_canvas_stroke_path(
        &mut self,
        element: u64,
        paint: &ae_js_vm::CanvasPathPaint<'_>,
        stroke: ae_js_vm::CanvasStroke,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        let commands = convert_canvas_commands(paint.commands);
        let dom_paint = convert_canvas_paint(paint, &commands);
        let dom_stroke = ae_dom::CanvasStrokeStyle {
            width: stroke.width,
            cap: match stroke.cap {
                ae_js_vm::CanvasLineCap::Butt => ae_dom::CanvasLineCap::Butt,
                ae_js_vm::CanvasLineCap::Round => ae_dom::CanvasLineCap::Round,
                ae_js_vm::CanvasLineCap::Square => ae_dom::CanvasLineCap::Square,
            },
            join: match stroke.join {
                ae_js_vm::CanvasLineJoin::Miter => ae_dom::CanvasLineJoin::Miter,
                ae_js_vm::CanvasLineJoin::Round => ae_dom::CanvasLineJoin::Round,
                ae_js_vm::CanvasLineJoin::Bevel => ae_dom::CanvasLineJoin::Bevel,
            },
            miter_limit: stroke.miter_limit,
        };
        self.with_canvas_at(index, |document| {
            document.stroke_canvas_path(slot, &dom_paint, dom_stroke)
        })
    }
    pub(super) fn dh_canvas_draw_image(
        &mut self,
        dst_element: u64,
        src_element: u64,
        draw: ae_js_vm::CanvasDrawImage,
    ) -> Result<(), DomHostError> {
        let (dst_index, dst_slot) = unpack(dst_element);
        let (src_index, src_slot) = unpack(src_element);
        let color_space = if draw.display_p3 {
            ae_dom::CanvasColorSpace::DisplayP3
        } else {
            ae_dom::CanvasColorSpace::Srgb
        };
        let blend = convert_canvas_blend(draw.blend);
        if dst_index == src_index {
            return self.with_canvas_at(dst_index, |document| {
                document.draw_canvas_from_canvas(
                    dst_slot,
                    src_slot,
                    ae_dom::CanvasDrawImage {
                        dst_width: draw.dst_width,
                        dst_height: draw.dst_height,
                        color_space,
                        src_width: draw.src_width,
                        src_height: draw.src_height,
                        sx: draw.sx,
                        sy: draw.sy,
                        sw: draw.sw,
                        sh: draw.sh,
                        dx: draw.dx,
                        dy: draw.dy,
                        dw: draw.dw,
                        dh: draw.dh,
                        transform: draw.transform,
                        alpha: draw.alpha,
                        blend,
                    },
                )
            });
        }
        // Cross-document canvas drawImage: read source pixels then composite into destination.
        let read_w = draw.src_width.min(4096);
        let read_h = draw.src_height.min(4096);
        let (_, rgba) = self.read_at(src_index, |document| {
            document.read_canvas_pixels(
                src_slot,
                draw.src_width,
                draw.src_height,
                0,
                0,
                read_w,
                read_h,
            )
        })?;
        #[allow(clippy::cast_possible_truncation)]
        let dest_x = draw.dx.round().clamp(-1e9, 1e9) as i64;
        #[allow(clippy::cast_possible_truncation)]
        let dest_y = draw.dy.round().clamp(-1e9, 1e9) as i64;
        self.with_canvas_at(dst_index, |document| {
            document.put_canvas_pixels(
                dst_slot,
                ae_dom::CanvasPutPixels {
                    bitmap_width: draw.dst_width,
                    bitmap_height: draw.dst_height,
                    color_space,
                    dx: dest_x,
                    dy: dest_y,
                    width: read_w,
                    height: read_h,
                    rgba: &rgba,
                },
            )
        })
    }
    pub(super) fn dh_range_string(
        &mut self,
        start: SelectionPoint,
        end: SelectionPoint,
    ) -> Result<String, DomHostError> {
        self.read(|document| {
            let range = Range::set(
                document,
                slot_of(start.node),
                start.offset,
                slot_of(end.node),
                end.offset,
            )?;
            range.extract(document)
        })
    }
    pub(super) fn dh_last_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.last_child(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    pub(super) fn dh_previous_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_at(index, |document| document.previous_sibling(slot))
            .map(|found| found.map(|slot| pack_in(index, slot)))
    }
    pub(super) fn dh_create_observer(&mut self) -> Result<u64, DomHostError> {
        let observer = self.with_no_layout(Document::create_observer)?;
        self.observers.push(observer);
        let handle = u64::try_from(self.observers.len() - 1)
            .map_err(|_| DomHostError::Host("too many mutation observers".to_owned()))?;
        Ok(handle)
    }
    pub(super) fn dh_observe(
        &mut self,
        observer: u64,
        target: u64,
        options: MutationObserverInit,
    ) -> Result<(), DomHostError> {
        let observer = self.observer(observer)?;
        let (index, target) = unpack(target);
        self.with_at_no_layout(index, |document| {
            document.observe(
                observer,
                target,
                ae_dom::ObserveOptions {
                    subtree: options.subtree,
                    child_list: options.child_list,
                    attributes: options.attributes,
                    attribute_old_value: options.attribute_old_value,
                    attribute_filter: options.attribute_filter,
                    character_data: options.character_data,
                    character_data_old_value: options.character_data_old_value,
                },
            )
        })
    }
    pub(super) fn dh_take_records(
        &mut self,
        observer: u64,
    ) -> Result<Vec<MutationRecord>, DomHostError> {
        let observer = self.observer(observer)?;
        self.with_no_layout(|document| document.take_records(observer))
            .map(|records| {
                records
                    .into_iter()
                    .map(|record| MutationRecord {
                        kind: match record.kind {
                            ae_dom::MutationKind::ChildList => MutationRecordKind::ChildList,
                            ae_dom::MutationKind::Attributes => MutationRecordKind::Attributes,
                            ae_dom::MutationKind::CharacterData => {
                                MutationRecordKind::CharacterData
                            }
                        },
                        target: pack(record.target),
                        added: record.added.into_iter().map(pack).collect(),
                        removed: record.removed.into_iter().map(pack).collect(),
                        previous_sibling: record.previous_sibling.map(pack),
                        next_sibling: record.next_sibling.map(pack),
                        attribute_name: record.attribute_name,
                        attribute_namespace: record.attribute_namespace,
                        old_value: record.old_value,
                    })
                    .collect()
            })
    }
    pub(super) fn dh_disconnect_observer(&mut self, observer: u64) -> Result<(), DomHostError> {
        let observer = self.observer(observer)?;
        self.with_no_layout(|document| document.disconnect(observer))
    }
    pub(super) fn dh_element_from_point(
        &mut self,
        document: u64,
        x: f64,
        y: f64,
    ) -> Result<Option<u64>, DomHostError> {
        let (index, _) = unpack(document);
        // Only the window document has a viewport. A parsed document does not.
        if index != 0 {
            return Ok(None);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |document| {
            let scene = self.cached_hit_scene(document, &overrides, &adopted)?;
            let slot = hit_test::element_from_point_in(&scene, viewport, document, x, y)?;
            Ok(slot.map(|slot| pack_in(index, slot)))
        })
    }
    pub(super) fn dh_elements_from_point(
        &mut self,
        document: u64,
        x: f64,
        y: f64,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, _) = unpack(document);
        if index != 0 {
            return Ok(Vec::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |document| {
            let scene = self.cached_hit_scene(document, &overrides, &adopted)?;
            let slots = hit_test::elements_from_point_in(&scene, viewport, document, x, y)?;
            Ok(slots.into_iter().map(|slot| pack_in(index, slot)).collect())
        })
    }
    pub(super) fn dh_viewport_size(&mut self) -> (f64, f64) {
        self.view().viewport()
    }
    pub(super) fn dh_computed_list_image(&mut self, element: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(String::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(String::new());
            }
            let styles = self.cached_styles(doc, false, &overrides, &adopted)?;
            Ok(styles
                .style(slot)
                .map_or_else(String::new, |style| style.list_image_css_text()))
        })
    }
    pub(super) fn dh_set_animated_list_image(
        &mut self,
        element: u64,
        value: Option<String>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        self.with_at(index, |doc| doc.set_animated_list_image(slot, value))?;
        // The marker animation writes a sampled `list-style-image`, which is a
        // cascade input (`Element::animated_list_image`).
        self.style.mark_dirty();
        Ok(())
    }
    pub(super) fn dh_set_animated_display(
        &mut self,
        element: u64,
        value: Option<String>,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        self.with_at(index, |doc| doc.set_animated_display(slot, value))?;
        // A Web Animations `display` sample is a cascade input
        // (`Element::animated_display`).
        self.style.mark_dirty();
        Ok(())
    }
    pub(super) fn dh_computed_display(&mut self, element: u64) -> Result<String, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(String::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            let styles = self.cached_styles(doc, false, &overrides, &adopted)?;
            hit_test::display_in(&styles, doc, slot)
        })
    }
    pub(super) fn dh_element_offsets(
        &mut self,
        element: u64,
    ) -> Result<ae_js_vm::ElementOffsets, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(ae_js_vm::ElementOffsets::EMPTY);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            let cached = self.cached_layout(doc, &overrides, &adopted)?;
            hit_test::offsets_in(&cached.0, &cached.1, doc, slot)
        })
    }
    /// The main document's viewport scroll offset.
    pub(super) fn dh_window_scroll_offset(&mut self) -> Result<Option<(f64, f64)>, DomHostError> {
        self.read_host_at(0, |document| {
            let (x, y) = document.scroll_offset();
            Ok(Some((f64::from(x), f64::from(y))))
        })
    }

    /// Scrolls the main document's viewport, so that paint follows the page's
    /// own scrolling and the page reads what a user scrolled.
    pub(super) fn dh_set_window_scroll_offset(
        &mut self,
        x: f64,
        y: f64,
    ) -> Result<bool, DomHostError> {
        let document = self.document_at(0)?;
        let mut borrowed = document
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        #[allow(clippy::cast_possible_truncation)]
        let next = (x.round() as i32, y.round() as i32);
        let moved = borrowed.scroll_offset() != next;
        borrowed.set_scroll_offset(next.0, next.1);
        drop(borrowed);
        if moved && let Ok(mut shared) = self.shared.try_borrow_mut() {
            shared.bump_paint_epoch();
        }
        Ok(true)
    }

    /// Records a CSSOM View §7 element scroll offset `(scrollLeft, scrollTop)`
    /// on the backing document so paint shifts the scroll container's contents.
    pub(super) fn dh_set_element_scroll_offset(
        &mut self,
        element: u64,
        x: f64,
        y: f64,
    ) -> Result<(), DomHostError> {
        // Every live document scrolls — nested `iframe`/`object` documents
        // included (CSSOM View §6.5); the paint epoch is shared, so one bump
        // repaints whichever frame shows the scroller.
        let (index, slot) = unpack(element);
        let doc = self.document_at(index)?;
        let mut borrowed = doc
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document is busy".to_owned()))?;
        #[allow(clippy::cast_possible_truncation)]
        let (sx, sy) = (x as f32, y as f32);
        let prev = borrowed.element_scroll_offset(slot);
        borrowed.set_element_scroll_offset(slot, sx, sy);
        let next = borrowed.element_scroll_offset(slot);
        drop(borrowed);
        if next != prev {
            if let Ok(mut shared) = self.shared.try_borrow_mut() {
                shared.bump_paint_epoch();
            }
            self.style.mark_dirty();
        }
        Ok(())
    }
    pub(super) fn dh_client_rects(
        &mut self,
        element: u64,
    ) -> Result<Vec<ClientRect>, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(Vec::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |doc| {
            let cached = self.cached_layout(doc, &overrides, &adopted)?;
            let resample = self.resample_time_for_layout(doc);
            let boxes = hit_test::boxes_in(&cached.0, &cached.1, viewport, doc, slot, resample)?;
            Ok(boxes.into_iter().map(hit_test::client_rect).collect())
        })
    }
    pub(super) fn dh_bounding_client_rect(
        &mut self,
        element: u64,
    ) -> Result<ClientRect, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(ClientRect::EMPTY);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |document| {
            let cached = self.cached_layout(document, &overrides, &adopted)?;
            let resample = self.resample_time_for_layout(document);
            let boxes =
                hit_test::boxes_in(&cached.0, &cached.1, viewport, document, slot, resample)?;
            let mut rect = hit_test::union_border_boxes(&boxes);
            let (scroll_x, scroll_y) = document.scroll_offset();
            rect.x -= f64::from(scroll_x);
            rect.y -= f64::from(scroll_y);
            Ok(rect)
        })
    }
    pub(super) fn dh_layout_box_metrics(
        &mut self,
        element: u64,
    ) -> Result<ae_js_vm::LayoutBoxMetrics, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            // A nested (`iframe`/`object`) document is measured in its own
            // viewport; one that nothing renders has no boxes (CSSOM View §6).
            let Some(viewport) = self.nested_viewport(index)? else {
                return Ok(ae_js_vm::LayoutBoxMetrics::EMPTY);
            };
            let cached = self.cached_nested_layout(index, viewport)?;
            return self.read_host_at(index, |document| {
                hit_test::box_metrics_in(&cached.0, &cached.1, viewport, document, slot)
            });
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        let viewport = self.view().viewport();
        self.read_host_at(index, |document| {
            let cached = self.cached_layout(document, &overrides, &adopted)?;
            hit_test::box_metrics_in(&cached.0, &cached.1, viewport, document, slot)
        })
    }
    pub(super) fn dh_intersection_clip_rect(
        &mut self,
        root: Option<u64>,
        target: u64,
    ) -> Result<Option<ClientRect>, DomHostError> {
        let (t_index, t_slot) = unpack(target);
        if t_index != 0 {
            return Ok(None);
        }
        let root_slot = match root {
            None => None,
            Some(r) => {
                let (r_index, r_slot) = unpack(r);
                if r_index != 0 {
                    return Ok(None);
                }
                Some(r_slot)
            }
        };
        let (overrides, adopted) = self.cssom_state_for_doc(t_index)?;
        let viewport = self.view().viewport();
        self.read_host_at(t_index, |document| {
            let cached = self.cached_layout(document, &overrides, &adopted)?;
            let resample = self.resample_time_for_layout(document);
            hit_test::intersection_clip_rect_in(
                &cached.0, &cached.1, viewport, document, root_slot, t_slot, resample,
            )
        })
    }
    pub(super) fn dh_computed_property_value(
        &mut self,
        element: u64,
        pseudo: Option<&str>,
        property: &str,
    ) -> Result<String, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(String::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(String::new());
            }
            let styles = self.cached_styles(doc, true, &overrides, &adopted)?;
            let Some(style) = styles.cssom_style(slot, pseudo) else {
                return Ok(String::new());
            };
            let viewport = self.view().viewport();
            let root_font_px = element_child(doc, doc.root())
                .ok()
                .flatten()
                .and_then(|root| styles.style(root))
                .map_or(16.0, |rs| rs.computed_font_size_px(16.0, viewport));
            Ok(style.cssom_property_value(property, root_font_px, viewport))
        })
    }
    pub(super) fn dh_computed_property_names(
        &mut self,
        element: u64,
        pseudo: Option<&str>,
    ) -> Result<Vec<String>, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(Vec::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(Vec::new());
            }
            let styles = self.cached_styles(doc, true, &overrides, &adopted)?;
            let Some(style) = styles.cssom_style(slot, pseudo) else {
                return Ok(Vec::new());
            };
            Ok(style.cssom_property_names())
        })
    }
    pub(super) fn dh_dom_mutation_epoch(&self) -> u64 {
        let Ok(mut shared) = self.shared.try_borrow_mut() else {
            return 0;
        };
        shared.sync_deltas();
        let scroll = shared
            .documents
            .first()
            .and_then(|doc| doc.try_borrow().ok())
            .map_or((0, 0), |doc| doc.scroll_offset());
        mix_revision(&[
            shared.delta_seq,
            shared.paint_epoch,
            self.style.epoch(),
            self.mutation_serial.get(),
            (u64::from(scroll.0.cast_unsigned()) << 32) | u64::from(scroll.1.cast_unsigned()),
        ])
    }
    pub(super) fn dh_layout_revision(&self) -> Option<u64> {
        let mut shared = self.shared.try_borrow_mut().ok()?;
        shared.sync_deltas();
        let doc = shared.documents.first()?.try_borrow().ok()?;
        let view = self.view();
        let (vw, vh) = view.viewport();
        let scroll = doc.scroll_offset();
        // Spec: CSS Animations 1 §3 / Intersection Observer §2.4 / Resize
        // Observer §3.4. Only advance the observer layout revision with the
        // document timeline when a geometry-affecting transition is running or
        // the view samples live `@keyframes` that can move or resize boxes.
        let has_geometry_anims = doc.has_geometry_affecting_transitions()
            || (view.samples_live_animation_clock()
                && doc.has_active_css_animations()
                && !matches!(
                    self.cached_anim_impact(&shared),
                    Some(AnimationLayoutImpact::None)
                ));
        let transition_clock = if has_geometry_anims {
            doc.transition_time_ms().to_bits()
        } else {
            0
        };
        let active_flag = u64::from(has_geometry_anims);
        Some(mix_revision(&[
            shared.delta_seq,
            self.style.epoch(),
            vw.to_bits(),
            vh.to_bits(),
            (u64::from(scroll.0.cast_unsigned()) << 32) | u64::from(scroll.1.cast_unsigned()),
            active_flag,
            transition_clock,
        ]))
    }
    pub(super) fn dh_typed_om_property_value(
        &mut self,
        element: u64,
        property: &str,
    ) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(None);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(None);
            }
            let styles = self.cached_styles(doc, true, &overrides, &adopted)?;
            let Some(style) = styles.cssom_style(slot, None) else {
                return Ok(None);
            };
            let viewport = self.view().viewport();
            let root_font_px = element_child(doc, doc.root())
                .ok()
                .flatten()
                .and_then(|root| styles.style(root))
                .map_or(16.0, |rs| rs.computed_font_size_px(16.0, viewport));
            Ok(style.typed_om_property_value(property, root_font_px, viewport))
        })
    }
    pub(super) fn dh_assigned_slot_node(
        &mut self,
        node_handle: u64,
    ) -> Result<Option<u64>, DomHostError> {
        let (index, node) = unpack(node_handle);
        let assigned = self.read_at(index, |doc| doc.assigned_slot_node(node))?;
        Ok(assigned.map(|slot| pack_in(index, slot)))
    }
    pub(super) fn dh_assign_slot(
        &mut self,
        slot_handle: u64,
        nodes: &[u64],
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(slot_handle);
        let mut unpacked = Vec::with_capacity(nodes.len());
        for &h in nodes {
            let (node_doc, node_slot) = unpack(h);
            if node_doc == index {
                unpacked.push(node_slot);
            }
        }
        self.with_at(index, |doc| doc.assign_slot(slot, &unpacked))?;
        // Slot assignment changes the flattened tree that `::slotted` and
        // shadow-scoped selectors match.
        self.style.mark_dirty();
        Ok(())
    }
    pub(super) fn dh_slot_assigned_nodes(
        &mut self,
        slot_handle: u64,
        flatten: bool,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(slot_handle);
        let nodes = self.read_at(index, |doc| doc.slot_assigned_nodes(slot, flatten))?;
        Ok(nodes.into_iter().map(|s| pack_in(index, s)).collect())
    }
    pub(super) fn dh_slot_assigned_elements(
        &mut self,
        slot_handle: u64,
        flatten: bool,
    ) -> Result<Vec<u64>, DomHostError> {
        let (index, slot) = unpack(slot_handle);
        let nodes = self.read_at(index, |doc| doc.slot_assigned_elements(slot, flatten))?;
        Ok(nodes.into_iter().map(|s| pack_in(index, s)).collect())
    }
    pub(super) fn dh_active_css_animations(
        &mut self,
        element: u64,
    ) -> Result<Vec<String>, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(Vec::new());
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(Vec::new());
            }
            let styles = self.cached_styles(doc, true, &overrides, &adopted)?;
            Ok(styles
                .style(slot)
                .map(|s| s.active_animations.clone())
                .unwrap_or_default())
        })
    }
    pub(super) fn dh_svg_set_current_time(
        &mut self,
        svg: u64,
        seconds: f64,
    ) -> Result<(), DomHostError> {
        let (index, _slot) = unpack(svg);
        self.read_host_at(index, |doc| {
            doc.set_smil_time_ms(seconds * 1000.0);
            Ok(())
        })
    }

    pub(super) fn dh_svg_current_time(&mut self, svg: u64) -> Result<f64, DomHostError> {
        let (index, _slot) = unpack(svg);
        self.read_host_at(index, |doc| Ok(doc.smil_time_ms() / 1000.0))
    }

    pub(super) fn dh_svg_pause_animations(
        &mut self,
        svg: u64,
        paused: bool,
    ) -> Result<(), DomHostError> {
        let (index, _slot) = unpack(svg);
        self.read_host_at(index, |doc| {
            doc.set_smil_paused(paused);
            Ok(())
        })
    }

    pub(super) fn dh_svg_animations_paused(&mut self, svg: u64) -> Result<bool, DomHostError> {
        let (index, _slot) = unpack(svg);
        self.read_host_at(index, |doc| Ok(doc.smil_paused()))
    }

    pub(super) fn dh_svg_animation_begin(
        &mut self,
        element: u64,
        offset_ms: f64,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        self.read_host_at(index, |doc| {
            doc.add_smil_begin_instant(slot, doc.smil_time_ms() + offset_ms);
            Ok(())
        })
    }

    pub(super) fn dh_svg_animation_end(
        &mut self,
        element: u64,
        offset_ms: f64,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(element);
        self.read_host_at(index, |doc| {
            doc.add_smil_end_instant(slot, doc.smil_time_ms() + offset_ms);
            Ok(())
        })
    }

    pub(super) fn dh_svg_text_char_count(&mut self, element: u64) -> Result<u32, DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Ok(0);
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Ok(0);
            }
            let styles = self.cached_styles(doc, false, &overrides, &adopted)?;
            let fonts = self.view().font_set_with_cssom(doc, &overrides, &adopted)?;
            let positions = svg::text_char_positions(doc, &styles, &fonts, slot)
                .map_err(|e| DomHostError::Host(e.to_string()))?;
            Ok(u32::try_from(positions.len()).unwrap_or(u32::MAX))
        })
    }
    pub(super) fn dh_svg_text_char_start_pos(
        &mut self,
        element: u64,
        char_index: u32,
    ) -> Result<(f64, f64), DomHostError> {
        let (index, slot) = unpack(element);
        if index != 0 {
            return Err(DomHostError::IndexSize(
                "charnum is out of bounds".to_owned(),
            ));
        }
        let (overrides, adopted) = self.cssom_state_for_doc(index)?;
        self.read_host_at(index, |doc| {
            if !doc.is_connected(slot).map_err(dom_host_error)? {
                return Err(DomHostError::IndexSize(
                    "charnum is out of bounds".to_owned(),
                ));
            }
            let styles = self.cached_styles(doc, false, &overrides, &adopted)?;
            let fonts = self.view().font_set_with_cssom(doc, &overrides, &adopted)?;
            let positions = svg::text_char_positions(doc, &styles, &fonts, slot)
                .map_err(|e| DomHostError::Host(e.to_string()))?;
            let idx = usize::try_from(char_index).unwrap_or(usize::MAX);
            positions
                .get(idx)
                .copied()
                .ok_or_else(|| DomHostError::IndexSize("charnum is out of bounds".to_owned()))
        })
    }
    pub(super) fn dh_set_pointer_position(
        &mut self,
        x: f64,
        y: f64,
    ) -> Result<(Option<u64>, Option<u64>), DomHostError> {
        let (overrides, adopted) = self.cssom_state_for_doc(0)?;
        let viewport = self.view().viewport();
        let hit = self.read_host_at(0, |doc| {
            let scene = self.cached_hit_scene(doc, &overrides, &adopted)?;
            hit_test::unretargeted_element_from_point_in(&scene, viewport, doc, x, y)
        })?;
        let moved = self.with_at_no_layout(0, |doc| {
            let previous = doc.hovered_element().map(|slot| pack_in(0, slot));
            let current = hit.map(|slot| pack_in(0, slot));
            doc.set_hovered_element(hit);
            Ok((previous, current))
        })?;
        // `:hover` is document state read by the cascade (Selectors 4 §9.2). A
        // pointer move inside the same element does not change it.
        if moved.0 != moved.1 {
            self.sync_primary_deltas();
            self.style.mark_dirty();
        }
        Ok(moved)
    }
    pub(super) fn dh_css_supports_condition(condition: &str) -> bool {
        ae_style::supports_condition_text(condition)
    }
    pub(super) fn dh_css_supports_declaration(property: &str, value: &str) -> bool {
        ae_style::supports_declaration_text(property, value)
    }
    pub(super) fn dh_css_property_is_supported(property: &str) -> bool {
        !property.starts_with("--") && ae_style::properties::is_known_property(property)
    }
    pub(super) fn dh_media_query_matches(&mut self, query: &str) -> (String, bool) {
        let tokens = ae_css::parser::parse_component_values_str(query);
        let list = ae_css::media::parse_media_query_list(&tokens);
        let env = hit_test::media_environment(self.view().viewport());
        let serialized = if list.queries.is_empty() {
            String::new()
        } else {
            list.queries
                .iter()
                .map(|q| match q {
                    ae_css::media::MediaQuery::NeverMatching => "not all".to_owned(),
                    _ => query.trim().to_owned(),
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        (serialized, list.matches(&env))
    }
    pub(super) fn dh_style_sheet_css_text(
        &mut self,
        owner: u64,
    ) -> Result<Option<String>, DomHostError> {
        let (index, slot) = unpack(owner);
        let (overrides, _) = self.cssom_state_for_doc(index)?;
        let view = self.view();
        self.read_host_at(index, |doc| view.sheet_css_text(doc, slot, &overrides))
    }
    pub(super) fn dh_set_style_sheet_css_text(
        &mut self,
        owner: u64,
        css_text: &str,
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(owner);
        let is_owner = self.read_at(index, |doc| {
            Ok(doc.is_connected(slot)? && stylesheets::is_sheet_owner(doc, slot)?)
        })?;
        if !is_owner {
            return Ok(());
        }
        let mut shared = self
            .shared
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        let old_css_text = shared
            .cssom_sheet_overrides
            .insert((index, slot), css_text.to_owned());
        if index == 0 {
            shared.record_delta(ae_dom::DomDelta::StyleSheetChanged {
                owner: slot,
                old_css_text,
                new_css_text: Some(css_text.to_owned()),
            });
        }
        drop(shared);
        // A CSSOM rule edit changes the cascade inputs.
        self.style.mark_dirty();
        Ok(())
    }
    pub(super) fn dh_set_adopted_style_sheets(
        &mut self,
        root: u64,
        sheets: &[String],
    ) -> Result<(), DomHostError> {
        let (index, slot) = unpack(root);
        let scope = self.read_at(index, |doc| {
            if slot == doc.root() {
                Ok(None)
            } else if let Some(host_slot) = doc.shadow_host(slot)? {
                Ok(Some(host_slot))
            } else {
                Err(DomError::TypeMismatch)
            }
        })?;
        let parsed: Vec<std::sync::Arc<ae_css::stylesheet::Stylesheet>> = sheets
            .iter()
            .map(|css| ae_css::stylesheet::Stylesheet::parse(css))
            .collect();
        let mut shared = self
            .shared
            .try_borrow_mut()
            .map_err(|_| DomHostError::Host("document table is busy".to_owned()))?;
        let new_count = parsed.len();
        let old_count = if parsed.is_empty() {
            shared
                .adopted_sheets
                .remove(&(index, scope))
                .map_or(0, |v| v.len())
        } else {
            shared
                .adopted_sheets
                .insert((index, scope), parsed)
                .map_or(0, |v| v.len())
        };
        if index == 0 {
            shared.record_delta(ae_dom::DomDelta::AdoptedSheetsChanged {
                shadow_host: scope,
                old_count,
                new_count,
            });
        }
        drop(shared);
        // `adoptedStyleSheets` participates in the cascade for that tree scope.
        self.style.mark_dirty();
        Ok(())
    }
    pub(super) fn dh_take_pending_stylesheet_links(&mut self) -> Vec<u64> {
        self.shared
            .try_borrow_mut()
            .map(|mut shared| shared.take_pending_stylesheet_links())
            .unwrap_or_default()
    }
    pub(super) fn dh_load_linked_stylesheet(
        &mut self,
        handle: u64,
    ) -> Result<ae_js_vm::LinkedStylesheetOutcome, DomHostError> {
        let (index, slot) = unpack(handle);
        self.read_host_at(index, |document| {
            let active = document.is_connected(slot).map_err(dom_host_error)?
                && stylesheets::is_active_stylesheet_link(document, slot)
                    .map_err(dom_host_error)?;
            if !active {
                return Ok(ae_js_vm::LinkedStylesheetOutcome::Skip);
            }
            match self.view().load_linked_stylesheet(document, slot)? {
                Some(false) => Ok(ae_js_vm::LinkedStylesheetOutcome::Failed),
                Some(true) | None => Ok(ae_js_vm::LinkedStylesheetOutcome::Loaded),
            }
        })
    }
}

//! Lay out a large text table once per size. Later frames keep its exact
//! height and rebuild only the rows that can paint.

use super::*;
use gpui::size;

const MIN_ROWS: usize = 128;

#[derive(Default)]
pub(super) struct Sources(HashMap<usize, Arc<Source>>);

pub(super) struct Source {
    header: Vec<Vec<Block>>,
    rows: Vec<Vec<Vec<Block>>>,
    pub(super) align: Vec<Align>,
    quote: Option<fell_render::QuoteTableLayout>,
}

impl Source {
    pub(super) fn cells(&self) -> TableCells<'_> {
        TableCells {
            header: &self.header,
            rows: &self.rows,
            quote: self.quote.as_ref(),
        }
    }
}

fn text_blocks(blocks: &[Block]) -> bool {
    fn text_inlines(inlines: &[Inline]) -> bool {
        inlines.iter().all(|inline| match inline {
            Inline::Link { .. } | Inline::Image { .. } => false,
            Inline::Emphasis(children) | Inline::Strong(children) | Inline::Strike(children) => {
                text_inlines(children)
            }
            _ => true,
        })
    }

    blocks.iter().all(|block| match block {
        Block::Table { .. } | Block::Image { .. } => false,
        Block::Paragraph { inlines } | Block::Heading { inlines, .. } => text_inlines(inlines),
        Block::Small { blocks } | Block::Quote { blocks } | Block::ReplyHeader { blocks } => {
            text_blocks(blocks)
        }
        Block::List { items, .. } => items.iter().all(|item| text_blocks(&item.blocks)),
        _ => true,
    })
}

impl Sources {
    pub(super) fn prepare(&mut self, blocks: &[Block]) {
        for block in blocks {
            match block {
                Block::Table {
                    header,
                    rows,
                    align,
                    quote,
                } => {
                    if rows.len() < MIN_ROWS
                        || quote
                            .as_ref()
                            .is_some_and(|quote| quote.preview || quote.reader.is_some())
                    {
                        continue;
                    }
                    if std::iter::once(header)
                        .chain(rows)
                        .flatten()
                        .all(|cell| text_blocks(cell))
                    {
                        self.0.insert(
                            rows.as_ptr() as usize,
                            Arc::new(Source {
                                header: header.clone(),
                                rows: rows.clone(),
                                align: align.clone(),
                                quote: quote.clone(),
                            }),
                        );
                    }
                }
                Block::Small { blocks }
                | Block::Quote { blocks }
                | Block::ReplyHeader { blocks } => {
                    self.prepare(blocks);
                }
                Block::List { items, .. } => {
                    for item in items {
                        self.prepare(&item.blocks);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn get(&self, rows: &[Vec<Vec<Block>>]) -> Option<&Arc<Source>> {
        self.0.get(&(rows.as_ptr() as usize))
    }
}

#[derive(PartialEq)]
struct LayoutKey {
    reader: Option<ReaderTable>,
    width: f32,
    prose: Option<(f32, f32)>,
    wide_inset: f32,
    text_style: gpui::TextStyle,
    scale: f32,
    rem: Pixels,
    marker_style: gpui::TextStyle,
    mono: Option<SharedString>,
    marker_width: f32,
    decimal_cell: Option<f32>,
    select: TextCtx,
}

struct CachedLayout {
    source: Arc<Source>,
    key: LayoutKey,
    measure: TableMeasure,
    rows: Vec<CachedRow>,
    height: Pixels,
}

struct CachedRow {
    index: usize,
    bounds: Bounds<Pixels>,
    selection: select::RowSelection,
}

pub(super) type RowCapture = Rc<RefCell<Vec<Bounds<Pixels>>>>;
type CacheState = Rc<RefCell<Option<Rc<CachedLayout>>>>;

#[derive(Clone)]
pub(super) struct LargeTable {
    source: Arc<Source>,
    layout: BlockColumn<'static>,
    palette: Palette,
    marker_style: gpui::TextStyle,
    mono: Option<SharedString>,
    marker_width: f32,
    decimal_cell: Option<f32>,
}

impl LargeTable {
    pub(super) fn new(
        source: Arc<Source>,
        layout: BlockColumn<'static>,
        context: BlockPaint,
    ) -> Self {
        Self {
            source,
            layout,
            palette: *context.palette,
            marker_style: context.markers.style.clone(),
            mono: context.markers.mono_family.clone(),
            marker_width: context.markers.top_level_width,
            decimal_cell: context.markers.decimal_cell,
        }
    }

    fn markers<'a>(&self, window: &'a Window) -> ListMarkerFont<'a> {
        ListMarkerFont {
            window,
            style: self.marker_style.clone(),
            mono_family: self.mono.clone(),
            top_level_width: self.marker_width,
            decimal_cell: self.decimal_cell,
        }
    }

    fn shell(&self) -> TableElement {
        TableElement {
            id: self.source.cells().id(),
            header: Vec::new(),
            rows: Vec::new(),
            align: self.source.align.clone(),
            span_rules: false,
            title_before_header: false,
            palette: self.palette,
            layout: self.layout,
            alternate: None,
            ink_alpha: 1.0,
            inner: None,
            measure: None,
            capture: None,
        }
    }

    fn key(&self, window: &Window) -> LayoutKey {
        LayoutKey {
            reader: self.layout.reader,
            width: self.layout.width,
            prose: self.layout.prose,
            wide_inset: self.layout.wide_inset,
            text_style: window.text_style(),
            scale: window.scale_factor(),
            rem: window.rem_size(),
            marker_style: self.marker_style.clone(),
            mono: self.mono.clone(),
            marker_width: self.marker_width,
            decimal_cell: self.decimal_cell,
            select: self.layout.select,
        }
    }
}

pub(super) struct LargeTableFrame {
    table: AnyElement,
    cold: Option<ColdLayout>,
}

struct ColdLayout {
    key: LayoutKey,
    capture: RowCapture,
    state: CacheState,
}

impl IntoElement for LargeTable {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for LargeTable {
    type RequestLayoutState = LargeTableFrame;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, LargeTableFrame) {
        // The cache's ID is not part of the descendants' IDs. Text
        // selection survives temporarily going back to the reflow tree.
        let id = ElementId::named_usize("native-table-layout", self.source.rows.as_ptr() as usize);
        let state = window.with_global_id(id, |id, window| {
            window.with_element_state(id, |state: Option<CacheState>, _| {
                let state = state.unwrap_or_default();
                (state.clone(), state)
            })
        });
        let key = self.key(window);
        let cached = state
            .borrow()
            .as_ref()
            .filter(|cached| Arc::ptr_eq(&cached.source, &self.source) && cached.key == key)
            .cloned();
        let (mut table, cold) = if let Some(cached) = cached {
            let layout = cached.measure.layout;
            let shell = self.shell();
            let rows = VisibleRows {
                table: self.clone(),
                cached,
            };
            (
                shell
                    .place_box(shell.table_box().child(rows), layout)
                    .into_any_element(),
                None,
            )
        } else {
            let gallery = ImageGallery::default();
            let markers = self.markers(window);
            let context = BlockPaint {
                palette: &self.palette,
                allow_remote: false,
                gallery: &gallery,
                markers: &markers,
            };
            let mut table = make_table(
                self.source.cells(),
                &self.source.align,
                context,
                self.layout,
                None,
            );
            let capture = RowCapture::default();
            table.capture = Some(capture.clone());
            (
                table.into_any_element(),
                Some(ColdLayout {
                    key,
                    capture,
                    state,
                }),
            )
        };
        let layout = table.request_layout(window, cx);
        (layout, LargeTableFrame { table, cold })
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        frame: &mut LargeTableFrame,
        window: &mut Window,
        cx: &mut App,
    ) {
        let capture_start = frame.cold.as_ref().map(|_| select::row_capture_start());
        frame.table.prepaint(window, cx);
        if let Some(cold) = frame.cold.take() {
            let bounds = std::mem::take(&mut *cold.capture.borrow_mut());
            let Some(origin) = bounds.first().map(|row| row.origin) else {
                return;
            };
            let selection = select::capture_rows(capture_start.expect("cold layout"), &bounds);
            if selection.iter().all(|row| row.leaves.is_empty()) {
                return;
            }
            let height = bounds.last().expect("recorded table rows").bottom() - origin.y;
            let table = frame
                .table
                .downcast_mut::<TableElement>()
                .expect("new table layout");
            let measure = table.measure.take().expect("measured table");
            let has_header = measure.layout.grid && !self.source.header.is_empty();
            let rows = bounds
                .into_iter()
                .zip(selection)
                .enumerate()
                .map(|(index, (mut bounds, selection))| {
                    bounds.origin -= origin;
                    CachedRow {
                        index: index + usize::from(!has_header),
                        bounds,
                        selection,
                    }
                })
                .collect();
            *cold.state.borrow_mut() = Some(Rc::new(CachedLayout {
                source: self.source.clone(),
                key: cold.key,
                measure,
                rows,
                height,
            }));
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        frame: &mut LargeTableFrame,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        frame.table.paint(window, cx);
    }
}

struct VisibleRows {
    table: LargeTable,
    cached: Rc<CachedLayout>,
}

impl IntoElement for VisibleRows {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for VisibleRows {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = gpui::Style::default();
        style.size.height = self.cached.height.into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let rows = &self.cached.rows;
        let viewport = window.content_mask().bounds;
        let first = rows.partition_point(|row| row.bounds.bottom() + bounds.top() < viewport.top());
        let end = rows.partition_point(|row| row.bounds.top() + bounds.top() <= viewport.bottom());
        let replay = |rows: &[CachedRow]| {
            select::replay_rows(
                rows.iter()
                    .map(|row| (&row.selection, bounds.origin + row.bounds.origin)),
            );
        };
        replay(&rows[..first]);
        let shell = self.table.shell();
        let measure = &self.cached.measure;
        let bases = shell.grid_bases(measure);
        let gallery = ImageGallery::default();
        let mut visible = Vec::with_capacity(end - first);
        for row in &rows[first..end] {
            let mut row_element = {
                let context = BlockPaint {
                    palette: &self.table.palette,
                    allow_remote: false,
                    gallery: &gallery,
                    markers: &self.table.markers(window),
                };
                let cells = self.table.source.cells().render_row(
                    row.index,
                    context,
                    self.table.layout,
                    None,
                    false,
                );
                if measure.layout.grid {
                    shell.grid_row(row.index, cells, &measure.widths, bases.as_deref())
                } else {
                    shell.stacked_row(row.index, cells, measure)
                }
            }
            .w(row.bounds.size.width)
            .into_any_element();
            let room = size(
                gpui::AvailableSpace::Definite(row.bounds.size.width),
                gpui::AvailableSpace::MaxContent,
            );
            row_element.prepaint_as_root(bounds.origin + row.bounds.origin, room, window, cx);
            visible.push(row_element);
        }
        replay(&rows[end..]);
        visible
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        rows: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for row in rows {
            row.paint(window, cx);
        }
    }
}

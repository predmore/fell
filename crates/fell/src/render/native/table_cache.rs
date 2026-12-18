//! Lay out a large table once per size. Later frames keep its exact
//! height and rebuild only the rows that can paint.

use super::*;
use crate::scroll_anchor::{NativeTableGeometry, NativeTablePath, NativeTableProbes};
use gpui::size;

const MIN_ROWS: usize = 128;

#[derive(Default)]
pub(super) struct Sources(HashMap<usize, Arc<Source>>);

pub(super) struct Source {
    header: Vec<Vec<Block>>,
    rows: Vec<Vec<Vec<Block>>>,
    pub(super) align: Vec<Align>,
    quote: Option<fell_render::QuoteTableLayout>,
    pub(super) gallery: ImageGallery,
    pub(super) has_remote: bool,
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

impl Source {
    fn copy(
        header: &[Vec<Block>],
        rows: &[Vec<Vec<Block>>],
        align: &[Align],
        quote: &Option<fell_render::QuoteTableLayout>,
        decoded: &HashMap<usize, CachedImage>,
    ) -> Self {
        let mut source = Self {
            header: header.to_vec(),
            rows: rows.to_vec(),
            align: align.to_vec(),
            quote: quote.clone(),
            gallery: ImageGallery::default(),
            has_remote: false,
        };
        let data = |blocks: &[Block]| {
            let mut data = Vec::new();
            walk_sources(blocks, &mut |source| {
                if let ImageSource::Data { bytes, .. } = source {
                    data.push(bytes.as_ptr() as usize);
                }
            });
            data
        };
        for (before, after) in header
            .iter()
            .chain(rows.iter().flatten())
            .zip(source.header.iter().chain(source.rows.iter().flatten()))
        {
            walk_sources(before, &mut |image| {
                source.has_remote |= matches!(image, ImageSource::Remote { .. });
            });
            for (source_key, cloned_key) in data(before).into_iter().zip(data(after)) {
                if let Some(image) = decoded.get(&source_key) {
                    source.gallery.decoded.insert(cloned_key, image.clone());
                }
            }
        }
        source
    }
}

impl Sources {
    pub(super) fn prepare(&mut self, blocks: &[Block], decoded: &HashMap<usize, CachedImage>) {
        for block in blocks {
            match block {
                Block::Table {
                    header,
                    rows,
                    align,
                    quote,
                } => {
                    if rows.len() < MIN_ROWS || quote.as_ref().is_some_and(|quote| quote.preview) {
                        continue;
                    }
                    self.0.insert(
                        rows.as_ptr() as usize,
                        Arc::new(Source::copy(header, rows, align, quote, decoded)),
                    );
                }
                Block::Small { blocks }
                | Block::Quote { blocks }
                | Block::ReplyHeader { blocks } => {
                    self.prepare(blocks, decoded);
                }
                Block::List { items, .. } => {
                    for item in items {
                        self.prepare(&item.blocks, decoded);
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

// Arc::make_mut in RemotePictures::insert disassociates this weak pointer
// even with a single strong owner. A decode changes the key, and the key
// lets the old raster data go when its last strong owner drops it.
struct PictureLayout(std::sync::Weak<HashMap<String, RemotePicture>>);

impl PartialEq for PictureLayout {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Weak::ptr_eq(&self.0, &other.0)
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
    allow_remote: bool,
    has_image_frame: bool,
    loading_images: bool,
    pictures: Option<PictureLayout>,
    probe_path: Option<NativeTablePath>,
}

struct CachedLayout {
    source: Arc<Source>,
    key: LayoutKey,
    measure: TableMeasure,
    rows: Vec<CachedRow>,
    height: Pixels,
    probes: Option<Rc<NativeTableGeometry>>,
}

struct CachedRow {
    index: usize,
    bounds: Bounds<Pixels>,
    selection: select::RowSelection,
    links: Rc<[links::CachedLink]>,
}

pub(super) type RowCapture = Rc<RefCell<Vec<Bounds<Pixels>>>>;
type CacheState = Rc<RefCell<Option<Rc<CachedLayout>>>>;

#[derive(Clone)]
pub(super) struct LargeTable {
    source: Arc<Source>,
    layout: BlockColumn<'static>,
    allow_remote: bool,
    has_image_frame: bool,
    loading_images: bool,
    pictures: Option<RemotePictures>,
    probes: Option<NativeTableProbes>,
    palette: Palette,
    marker_style: gpui::TextStyle,
    mono: Option<SharedString>,
    marker_width: f32,
    decimal_cell: Option<f32>,
}

impl LargeTable {
    pub(super) fn new(
        source: Arc<Source>,
        layout: BlockColumn<'_>,
        context: BlockPaint,
        probes: Option<NativeTableProbes>,
    ) -> Self {
        let has_image_frame = source.has_remote && layout.remote_images.is_some();
        let allow_remote = source.has_remote && context.allow_remote;
        let loading_images =
            has_image_frame && layout.remote_images.is_some_and(|frame| frame.loading);
        let pictures = layout
            .remote_images
            .filter(|_| allow_remote)
            .and_then(|frame| frame.pictures)
            .cloned();
        Self {
            source,
            layout: layout.without_images(),
            allow_remote,
            has_image_frame,
            loading_images,
            pictures,
            probes,
            palette: *context.palette,
            marker_style: context.markers.style.clone(),
            mono: context.markers.mono_family.clone(),
            marker_width: context.markers.top_level_width,
            decimal_cell: context.markers.decimal_cell,
        }
    }

    fn columns(&self) -> BlockColumn<'_> {
        BlockColumn {
            remote_images: self.has_image_frame.then_some(RemoteImageFrame {
                pictures: self.pictures.as_ref(),
                prior: None,
                progress: 1.,
                caption_opacity: u8::MAX,
                loading: self.loading_images,
                handoff: None,
            }),
            ..self.layout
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
        table_shell(
            self.source.cells(),
            &self.source.align,
            self.palette,
            self.layout,
        )
    }

    fn key(&self, window: &Window) -> LayoutKey {
        LayoutKey {
            // Focus changes the card fill while the row bounds stay put.
            reader: self
                .layout
                .reader
                .map(|reader| ReaderTable { fill: 0, ..reader }),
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
            allow_remote: self.allow_remote,
            has_image_frame: self.has_image_frame,
            loading_images: self.loading_images,
            pictures: self
                .pictures
                .as_ref()
                .map(|pictures| PictureLayout(Arc::downgrade(&pictures.decoded))),
            probe_path: self.probes.as_ref().map(|probes| probes.path.clone()),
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
            let markers = self.markers(window);
            let context = BlockPaint {
                palette: &self.palette,
                allow_remote: self.allow_remote,
                gallery: &self.source.gallery,
                markers: &markers,
            };
            let probes = self.probes.as_ref().map(NativeTableProbes::section);
            let mut table = make_table(
                self.source.cells(),
                &self.source.align,
                context,
                self.columns(),
                probes.as_ref(),
            );
            // A held preview can reuse the live geometry. Keep it until
            // links return, including when a passive frame has a different
            // width and needs its own layout.
            let cold = self.layout.links.then(|| {
                let capture = RowCapture::default();
                table.capture = Some(capture.clone());
                ColdLayout {
                    key,
                    capture,
                    state,
                }
            });
            (table.into_any_element(), cold)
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
        if !self.layout.links {
            select::without_selection_scope(|| frame.table.prepaint(window, cx));
        } else if let Some(cold) = frame.cold.take() {
            let capture_start = select::row_capture_start();
            let links = links::capture_links(|| {
                frame.table.prepaint(window, cx);
            });
            let mut links = links.into_iter().peekable();
            let bounds = std::mem::take(&mut *cold.capture.borrow_mut());
            let Some(origin) = bounds.first().map(|row| row.origin) else {
                return;
            };
            let selection = select::capture_rows(capture_start, &bounds);
            if selection.is_empty() {
                return;
            }
            let height = bounds.last().expect("recorded table rows").bottom() - origin.y;
            let table = frame
                .table
                .downcast_mut::<TableElement>()
                .expect("new table layout");
            let measure = table.measure.take().expect("measured table");
            let has_header = measure.layout.grid && !self.source.header.is_empty();
            let has_title = !measure.layout.grid && table.title_before_header;
            let rows = bounds
                .into_iter()
                .zip(selection)
                .enumerate()
                .map(|(index, (mut bounds, selection))| {
                    let mut row_links = Vec::new();
                    while let Some(mut link) =
                        links.next_if(|link| link.top < f32::from(bounds.bottom()))
                    {
                        link.make_relative(bounds.top().into());
                        row_links.push(link);
                    }
                    bounds.origin -= origin;
                    // A stacked title occupies row 0. Its header row
                    // becomes field labels, so the next painted row is 2.
                    let index = if has_header || has_title && index == 0 {
                        index
                    } else {
                        index + 1
                    };
                    CachedRow {
                        index,
                        bounds,
                        selection,
                        links: row_links.into(),
                    }
                })
                .collect();
            *cold.state.borrow_mut() = Some(Rc::new(CachedLayout {
                source: self.source.clone(),
                key: cold.key,
                measure,
                rows,
                height,
                probes: self
                    .probes
                    .as_ref()
                    .map(|probes| probes.capture(origin.y, window)),
            }));
        } else {
            frame.table.prepaint(window, cx);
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

impl Element for VisibleRows {
    type RequestLayoutState = ();
    type PrepaintState = Vec<(usize, AnyElement)>;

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
        let layout = window.request_layout(style, [], cx);
        if let Some((probes, geometry)) =
            self.table.probes.as_ref().zip(self.cached.probes.as_ref())
        {
            probes.project(layout, geometry.clone());
        }
        (layout, ())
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
        let shell = self.table.shell();
        let measure = &self.cached.measure;
        let bases = shell.grid_bases(measure);
        let interactive = self.table.layout.links;
        let replay = |skip: &[CachedRow]| {
            if interactive {
                select::replay_rows(
                    skip.iter()
                        .map(|row| (&row.selection, bounds.origin + row.bounds.origin)),
                );
            }
        };
        let mut visible = Vec::with_capacity(end - first);
        let mut skipped = 0;
        // Tab still stops at the links of unbuilt rows, in document order.
        // A run of unbuilt rows shares one element of stops.
        let mut stops: Vec<&links::CachedLink> = Vec::new();
        let flush_stops = |stops: &mut Vec<&links::CachedLink>,
                           visible: &mut Vec<_>,
                           window: &mut Window,
                           cx: &mut App| {
            if stops.is_empty() {
                return;
            }
            let mut element = links::tab_stops(stops.iter().copied());
            let none = gpui::AvailableSpace::Definite(px(0.));
            element.prepaint_as_root(bounds.origin, size(none, none), window, cx);
            visible.push((usize::MAX, element));
            stops.clear();
        };
        for (index, row) in rows.iter().enumerate() {
            let origin = bounds.origin + row.bounds.origin;
            let locate_links = || {
                for link in row.links.iter() {
                    link.locate(origin.y.into());
                }
            };
            if !((first..end).contains(&index)
                || interactive && row.links.iter().any(|link| link.focused(window)))
            {
                locate_links();
                if interactive {
                    stops.extend(row.links.iter());
                }
                continue;
            }
            flush_stops(&mut stops, &mut visible, window, cx);
            replay(&rows[skipped..index]);
            skipped = index + 1;
            let mut row_element = {
                let context = BlockPaint {
                    palette: &self.table.palette,
                    allow_remote: self.table.allow_remote,
                    gallery: &self.table.source.gallery,
                    markers: &self.table.markers(window),
                };
                let cells = self.table.source.cells().render_row(
                    row.index,
                    context,
                    self.table.columns(),
                    None,
                    false,
                );
                if measure.layout.grid {
                    shell.grid_row(row.index, cells, &measure.widths, bases.as_deref())
                } else if row.index == 0 {
                    shell.stacked_title(cells)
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
            if interactive {
                links::with_cached_links(row.links.clone(), || {
                    row_element.prepaint_as_root(origin, room, window, cx);
                });
            } else {
                row_element.prepaint_as_root(origin, room, window, cx);
                locate_links();
            }
            visible.push((index, row_element));
        }
        flush_stops(&mut stops, &mut visible, window, cx);
        replay(&rows[skipped..]);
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
        // Div registers focus handles during paint, so rows and the tab
        // stops of unbuilt rows paint in document order.
        for (_, row) in rows {
            row.paint(window, cx);
        }
    }
}

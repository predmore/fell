//! The bounded grid used by outgoing tables and their native quote preview.

const MAX_COLUMNS: usize = 1_000;
const MAX_SLOTS: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuoteCellPosition {
    row: u32,
    column: u16,
    rowspan: u16,
    colspan: u16,
}

impl QuoteCellPosition {
    pub fn new(row: usize, column: usize, rowspan: usize, colspan: usize) -> Self {
        Self {
            row: row.try_into().expect("bounded quote row"),
            column: column.try_into().expect("bounded quote column"),
            rowspan: rowspan.try_into().expect("bounded row span"),
            colspan: colspan.try_into().expect("bounded column span"),
        }
    }

    pub fn row(self) -> usize {
        self.row as usize
    }

    pub fn column(self) -> usize {
        self.column.into()
    }

    pub fn rowspan(self) -> usize {
        self.rowspan.into()
    }

    pub fn colspan(self) -> usize {
        self.colspan.into()
    }
}

/// Source positions indexed by the reader's painted rows and cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuoteTableLayout {
    pub columns: usize,
    pub rows: Vec<Vec<Option<QuoteCellPosition>>>,
    /// The native quote preview uses coverage for its rules and stacked rows.
    pub preview: bool,
    /// Received tables with independent columns and a displaced cell have
    /// a native grid. Redundant spans and decorative cells use the usual reader.
    pub reader: Option<ReceivedTableLayout>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceivedTableLayout {
    pub align: Vec<crate::Align>,
    pub title_before_header: bool,
    /// Source cell indices for each visible grid slot, including coverage.
    pub slots: Vec<Vec<Option<(usize, usize)>>>,
}

#[derive(Debug)]
pub struct QuoteTable<T> {
    rows: Vec<Vec<QuoteTableCell<T>>>,
    columns: usize,
}

#[derive(Debug)]
pub struct QuoteTableCell<T> {
    pub position: QuoteCellPosition,
    pub value: T,
}

pub enum QuoteTableSlot<'a, T> {
    Cell(&'a QuoteTableCell<T>),
    Covered(&'a QuoteTableCell<T>),
    Empty,
}

pub(crate) enum ColumnEvidence {
    Spacer,
    Empty,
    Data,
}

impl<T> QuoteTable<T> {
    /// Place cells in source order, skipping slots occupied by earlier rows.
    pub(crate) fn from_source(
        rows: Vec<Vec<(usize, usize, T)>>,
        limit_title_span: bool,
    ) -> Option<Self> {
        let row_count = rows.len();
        let width_limit = MAX_COLUMNS.min(MAX_SLOTS.checked_div(row_count)?);
        let mut titles = Vec::new();
        let mut occupied = vec![0; width_limit];
        let mut columns = 0;
        let mut placed = Vec::with_capacity(row_count);
        for (row, cells) in rows.into_iter().enumerate() {
            let mut end = 0;
            let only_cell = cells.len() == 1;
            let mut placed_row = Vec::with_capacity(cells.len());
            for (mut colspan, rowspan, value) in cells {
                if limit_title_span
                    && only_cell
                    && colspan > 1
                    && rowspan == 1
                    && occupied.iter().all(|&until| until <= row)
                {
                    // A standalone title doesn't position any other cell.
                    // Its final span comes from the placed data rows.
                    titles.push((row, colspan));
                    colspan = 1;
                }
                let column = end
                    + occupied
                        .get(end..)?
                        .windows(colspan)
                        .position(|slots| slots.iter().all(|&until| until <= row))?;
                end = column + colspan;
                occupied[column..end].fill(row + rowspan);
                columns = columns.max(end);
                placed_row.push(QuoteTableCell {
                    position: QuoteCellPosition::new(row, column, rowspan, colspan),
                    value,
                });
            }
            placed.push(placed_row);
        }
        for (row, colspan) in titles {
            placed[row][0].position.colspan = colspan.min(columns) as u16;
        }
        Some(Self {
            rows: placed,
            columns,
        })
    }

    /// Crop to the selected rows and columns. Unselected cells in the
    /// rectangle are empty, including spans starting above the excerpt.
    pub fn excerpt(
        rows: std::ops::Range<usize>,
        columns: std::ops::Range<usize>,
        cells: impl IntoIterator<Item = QuoteTableCell<T>>,
    ) -> Option<Self> {
        if columns.is_empty()
            || columns.len() > MAX_COLUMNS
            || rows.len().checked_mul(columns.len())? > MAX_SLOTS
        {
            return None;
        }
        let mut placed: Vec<Vec<_>> = (0..rows.len()).map(|_| Vec::new()).collect();
        for mut cell in cells {
            let at = cell.position;
            if !rows.contains(&at.row()) || !columns.contains(&at.column()) {
                return None;
            }
            let row = at.row() - rows.start;
            let column = at.column() - columns.start;
            let rowspan = at.rowspan().clamp(1, rows.end - at.row());
            let colspan = at.colspan().clamp(1, columns.end - at.column());
            cell.position = QuoteCellPosition::new(row, column, rowspan, colspan);
            placed[row].push(cell);
        }
        Some(Self {
            rows: placed,
            columns: columns.len(),
        })
    }

    pub(crate) fn cells(&self) -> impl Iterator<Item = &QuoteTableCell<T>> {
        self.rows.iter().flatten()
    }

    pub(crate) fn columns(&self) -> usize {
        self.columns
    }

    /// Drop a column with spacer evidence and no data of its own. A
    /// spanning cell can cross the dropped column and shrink.
    pub(crate) fn drop_spacers(&mut self, evidence: impl Fn(&T) -> ColumnEvidence) {
        let mut proven = vec![false; self.columns];
        let mut keep = vec![false; self.columns];
        for cell in self.cells() {
            let at = cell.position;
            if at.colspan() == 1 {
                match evidence(&cell.value) {
                    ColumnEvidence::Spacer => proven[at.column()] = true,
                    ColumnEvidence::Data => keep[at.column()] = true,
                    ColumnEvidence::Empty => {}
                }
            }
        }
        for (keep, proven) in keep.iter_mut().zip(proven) {
            *keep |= !proven;
        }
        for cell in self.cells().filter(|cell| cell.position.colspan() > 1) {
            let at = cell.position;
            if !keep[at.column()..at.column() + at.colspan()].contains(&true) {
                keep[at.column()] = true;
            }
        }
        let offsets: Vec<_> = std::iter::once(0)
            .chain(keep.into_iter().scan(0, |offset, keep| {
                *offset += usize::from(keep);
                Some(*offset)
            }))
            .collect();
        for row in &mut self.rows {
            row.retain_mut(|cell| {
                let at = cell.position;
                let start = offsets[at.column()];
                let colspan = offsets[at.column() + at.colspan()] - start;
                cell.position = QuoteCellPosition::new(at.row(), start, at.rowspan(), colspan);
                colspan != 0
            });
        }
        self.columns = offsets[self.columns];
    }

    /// Materialize only the bounded grid. A span's text belongs to its
    /// first slot, even when several following slots are covered.
    pub fn slots(&self) -> Vec<Vec<QuoteTableSlot<'_, T>>> {
        use QuoteTableSlot::{Cell, Covered, Empty};
        let mut slots: Vec<Vec<_>> = (0..self.rows.len())
            .map(|_| (0..self.columns).map(|_| Empty).collect())
            .collect();
        for cell in self.cells() {
            let at = cell.position;
            for row in &mut slots[at.row()..at.row() + at.rowspan()] {
                row[at.column()..at.column() + at.colspan()].fill_with(|| Covered(cell));
            }
            slots[at.row()][at.column()] = Cell(cell);
        }
        slots
    }
}

// Runs once in the isolated world, after the snapshot's viewport has settled.
((width, height) => {
    const body = document.body;
    const blocks = [];
    const contexts = new WeakMap();
    const ordinals = new WeakMap();
    const markedItems = new WeakSet();
    const segmenter = new Intl.Segmenter(undefined, {granularity: 'word'});
    const graphemes = new Intl.Segmenter(undefined, {granularity: 'grapheme'});
    const range = document.createRange();
    const transparent = color => color === 'transparent' ||
        /^rgba\([^,]+,[^,]+,[^,]+,\s*0(?:\.0+)?\s*\)$/.test(color) ||
        /\/\s*0(?:\.0+)?%?\s*\)$/.test(color);
    const cssSpace = /^[\t\n\f\r ]+$/;
    const inlineBoxes = new Set(['inline-block', 'inline-flex', 'inline-grid', 'inline-table']);
    const layoutBoxes = new Set(['flex', 'inline-flex', 'grid', 'inline-grid']);
    const caretRuns = [];
    const maxNodes = 30000;
    let remaining = 20000;
    let nodes = 0;
    let tableNodes = 0;
    let previous = null;
    let previousInlineBox = null;
    let previousItem = null;
    let block = null;
    let pending = '';
    let trailingSpace = false;
    let tableId = 0;

    const layoutItem = (owner, node, outer) => ({owner, node, outer, depth: (outer?.depth ?? 0) + 1});

    const readsAsData = table => {
        let dataRows = 0;
        for (const row of table.rows) {
            if (++tableNodes > maxNodes) return false;
            let filled = 0;
            for (const cell of row.cells) {
                if (++tableNodes > maxNodes) return false;
                const text = cell.textContent.trim();
                if (text.length > 60 || cell.querySelector('br')) return false;
                if (text) filled++;
            }
            if (filled >= 2) dataRows++;
        }
        return dataRows >= 2;
    };

    const context = element => {
        if (contexts.has(element)) return contexts.get(element);
        const parent = element === body ? root : contexts.get(element.parentElement);
        const style = getComputedStyle(element);
        const tag = element.tagName;
        const hidden = parent.hidden || style.display === 'none' ||
            style.contentVisibility === 'hidden' || Number(style.opacity) === 0;
        const layout = layoutBoxes.has(style.display) ? {
            singleFlexLine: style.display.endsWith('flex') && style.flexWrap === 'nowrap',
            horizontal: style.flexDirection.startsWith('row'),
        } : style.display === 'contents' ? parent.layout : null;
        const current = {
            box: parent.box, hidden, visible: style.visibility === 'visible' &&
                !transparent(style.color) && !transparent(style.webkitTextFillColor),
            preserve: /^(pre|pre-wrap|break-spaces)$/.test(style.whiteSpace),
            keepNewlines: style.whiteSpace === 'pre-line', rtl: style.direction === 'rtl',
            block: parent.block, inlineBox: parent.inlineBox, quote: parent.quote,
            layout, layoutItem: parent.layoutItem,
            list: parent.list, item: parent.item,
            table: parent.table, cell: parent.cell, clipTarget: parent.clipTarget
        };
        if (tag === 'BLOCKQUOTE') current.quote = Math.min(parent.quote + 1, 20);
        if (tag === 'UL' || tag === 'OL') current.list = Math.min(parent.list + 1, 20);
        if (tag === 'LI') current.item = element;
        if (tag === 'TABLE') {
            const presentation = /^(presentation|none)$/i.test(element.getAttribute('role') ?? '');
            const layout = element.querySelector('table') ||
                !Array.prototype.some.call(element.rows, row => row.cells.length > 1) ||
                (presentation && !readsAsData(element));
            current.table = layout ? null : ++tableId;
            current.cell = null;
        }
        if ((tag === 'TD' || tag === 'TH') && current.table !== null) {
            current.cell = [current.table, element.parentElement.rowIndex, element.cellIndex];
        }
        if (parent.layout && !hidden && style.display !== 'contents' &&
            !['BLOCKQUOTE', 'OL', 'UL', 'LI', 'TABLE', 'TD', 'TH'].includes(tag) &&
            !/^(absolute|fixed)$/.test(style.position)) {
            current.layoutItem = layoutItem(parent.layout, element, parent.layoutItem);
        } else if (inlineBoxes.has(style.display)) {
            current.inlineBox = element;
        } else if (!['inline', 'contents', 'ruby', 'ruby-text', 'ruby-base'].includes(style.display)) {
            current.block = element;
            current.inlineBox = null;
        }
        // Limit the text to the part the bitmap can actually show, including
        // common overflow-hidden wrappers used for newsletter preheaders.
        const clipsOverflow = style.display !== 'inline' && style.display !== 'contents';
        const cropX = clipsOverflow && /^(hidden|clip|scroll|auto)$/.test(style.overflowX);
        const cropY = clipsOverflow && /^(hidden|clip|scroll|auto)$/.test(style.overflowY);
        const inset = /^inset\(([^()]*)\)$/.exec(style.clipPath);
        if (style.clipPath && style.clipPath !== 'none' && !inset) {
            current.clipTarget = {element, pointerDisabled: style.pointerEvents === 'none'};
        }
        const clip = /^(absolute|fixed)$/.test(style.position)
            && /^rect\(([^,]+), ([^,]+), ([^,]+), ([^)]+)\)$/.exec(style.clip);
        if (!hidden && (cropX || cropY || clip || inset)) {
            const box = element.getBoundingClientRect();
            const [left, top, right, bottom] = parent.box;
            const x = box.left + element.clientLeft;
            const y = box.top + element.clientTop;
            const edge = (at, fallback) => clip && clip[at] !== 'auto' ? parseFloat(clip[at]) : fallback;
            current.box = [
                Math.max(left, cropX ? x : left, box.left + edge(4, -Infinity)),
                Math.max(top, cropY ? y : top, box.top + edge(1, -Infinity)),
                Math.min(right, cropX ? x + element.clientWidth : right, box.left + edge(2, Infinity)),
                Math.min(bottom, cropY ? y + element.clientHeight : bottom, box.top + edge(3, Infinity))
            ];
            if (inset) {
                const offsets = inset[1].split(' round ')[0].trim().split(/\s+/);
                const [t, r = t, b = t, l = r] = offsets;
                const px = (value, size) => value.endsWith('%')
                    ? parseFloat(value) * size / 100 : parseFloat(value);
                const [left, top, right, bottom] = current.box;
                current.box = [
                    Math.max(left, box.left + px(l, box.width)),
                    Math.max(top, box.top + px(t, box.height)),
                    Math.min(right, box.right - px(r, box.width)),
                    Math.min(bottom, box.bottom - px(b, box.height))
                ];
            }
        }
        contexts.set(element, current);
        return current;
    };
    const root = {
        box: [0, 0, width, height], hidden: false, block: body, inlineBox: null,
        quote: 0, list: 0, item: null, table: null, cell: null, clipTarget: null,
        layout: null, layoutItem: null
    };
    if (context(body).hidden) return blocks;
    const walker = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
        acceptNode(node) {
            if (++nodes > maxNodes) return NodeFilter.FILTER_ACCEPT;
            if (node.nodeType === Node.TEXT_NODE) return NodeFilter.FILTER_ACCEPT;
            return context(node).hidden ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
        }
    });
    const marker = item => {
        const list = item.parentElement;
        const style = getComputedStyle(item).listStyleType;
        if (style === 'none') {
            return list.hasAttribute('data-fell-reader-bullet') ? {style: 'disc', ordinal: null} : null;
        }
        if (list.tagName !== 'OL' || /^(disc|circle|square)$/.test(style)) return {style, ordinal: null};
        if (!ordinals.has(list)) {
            const items = Array.from(list.children).filter(child => child.tagName === 'LI');
            let value = list.hasAttribute('start') ? list.start : list.reversed ? items.length : 1;
            for (const child of items) {
                if (child.hasAttribute('value')) value = child.value;
                ordinals.set(child, value);
                value += list.reversed ? -1 : 1;
            }
            ordinals.set(list, true);
        }
        return {style, ordinal: ordinals.get(item) ?? null};
    };
    const newBlock = ctx => {
        const item = ctx.item;
        const firstItem = item && !markedItems.has(item);
        block = {quote: ctx.quote, list: ctx.list, line: !!item, cell: ctx.cell,
            marker: firstItem ? marker(item) : null, runs: []};
        blocks.push(block);
        previous = ctx.block;
        previousInlineBox = null;
        previousItem = null;
        if (item) markedItems.add(item);
        pending = '';
        trailingSpace = false;
    };
    const itemSeparator = (a, b) => {
        // Keep DOM copy order, using each item's painted row for the separator.
        if (a.owner.singleFlexLine) return a.owner.horizontal ? ' ' : '\n';
        const bounds = node => {
            if (node.nodeType === Node.ELEMENT_NODE) return node.getBoundingClientRect();
            range.selectNodeContents(node);
            return range.getBoundingClientRect();
        };
        const first = bounds(a.node);
        const next = bounds(b.node);
        return first.top < next.bottom && next.top < first.bottom ? ' ' : '\n';
    };
    const layoutSeparator = (a, b) => {
        // Nested layouts can still be siblings in an outer flex or grid.
        while (a && b && a !== b) {
            if (a.owner === b.owner) return itemSeparator(a, b);
            if (a.depth >= b.depth) a = a.outer;
            else b = b.outer;
        }
        return '';
    };
    const append = (ctx, text, rects, isSpace) => {
        if (previous !== ctx.block) newBlock(ctx);
        const item = ctx.layoutItem;
        const separator = layoutSeparator(previousItem, item);
        if (separator === '\n' || (separator && !pending && !trailingSpace)) pending = separator;
        previousItem = item;
        // Independent inline boxes can touch with no authored space between them.
        const box = ctx.inlineBox;
        if (!isSpace && !ctx.preserve && !pending && box && previousInlineBox &&
            !box.contains(previousInlineBox) && !previousInlineBox.contains(box)) pending = ' ';
        const value = isSpace && !ctx.preserve ? ' ' : text;
        const run = {before: pending, text: value, rects, rtl: ctx.rtl};
        block.runs.push(run);
        previousInlineBox = isSpace ? null : box;
        pending = '';
        trailingSpace = isSpace && !ctx.preserve;
        return run;
    };
    const hitsClip = (target, x, y) => {
        if (!target) return true;
        const left = window.scrollX;
        const top = window.scrollY;
        try {
            if (x - left >= window.innerWidth) {
                window.scrollTo({left: x - window.innerWidth / 2, behavior: 'instant'});
            }
            const hit = document.elementFromPoint(x - window.scrollX, y - window.scrollY);
            return hit && target.element.contains(hit);
        } finally {
            if (window.scrollX !== left || window.scrollY !== top) {
                window.scrollTo({left, top, behavior: 'instant'});
            }
        }
    };
    const measure = (node, start, length, ctx, cluster) => {
        const [left, top, right, bottom] = ctx.box;
        range.setStart(node, start);
        range.setEnd(node, start + length);
        const rects = [];
        let clipped = false;
        for (const rect of range.getClientRects()) {
            if (rect.width <= 0 || rect.height <= 0) continue;
            const x = Math.max(left, rect.left);
            const y = Math.max(top, rect.top);
            const end = Math.min(right, rect.right);
            const endY = Math.min(bottom, rect.bottom);
            clipped ||= x !== rect.left || y !== rect.top || end !== rect.right || endY !== rect.bottom;
            // At a crop edge, only keep a grapheme whose center is visible.
            if (cluster) {
                const centerX = rect.left + rect.width / 2;
                const centerY = rect.top + rect.height / 2;
                if (centerX < left || centerX >= right || centerY < top || centerY >= bottom) continue;
                if (!hitsClip(ctx.clipTarget, centerX, centerY)) continue;
            }
            if (end > x && endY > y) rects.push([x, y, end - x, endY - y]);
            if (rects.length === 32) break;
        }
        return {rects, clipped};
    };
    const spend = () => --remaining >= 0;
    const appendMeasured = (ctx, node, start, text, rects, space) => {
        const run = append(ctx, text, rects, space);
        if (!space && rects.length === 1 && text.length > 1 && text.length <= 32) {
            caretRuns.push({node, start, run});
        }
    };
    const splitWrapped = (ctx, node, start, parts, from, to, measured) => {
        if (!measured.rects.length) return;
        if (measured.rects.length === 1 && !measured.clipped) {
            appendMeasured(ctx, node, start + from, node.data.slice(start + from, start + to),
                measured.rects, false);
        } else {
            // A single rectangle covers a visual run. Only subdivide ranges
            // that cross a wrap or crop, keeping each grapheme intact.
            const part = parts.containing((from + to) >> 1);
            const mid = part.index > from ? part.index : part.index + part.segment.length;
            if (mid === to) {
                if (!spend()) return;
                const {rects} = measure(node, start + from, to - from, ctx, true);
                if (rects.length) append(ctx, part.segment, rects, false);
                return;
            }
            for (const [a, b] of [[from, mid], [mid, to]]) {
                if (!spend()) break;
                splitWrapped(ctx, node, start, parts, a, b,
                    measure(node, start + a, b - a, ctx, false));
            }
        }
    };
    const probeText = (node, ctx, text) => {
        // Iterate Unicode word boundaries (including scripts without spaces).
        // A limit on the input as well as on the output bounds pathological nodes.
        const bounded = text.slice(0, 65536).replace(/[\uD800-\uDBFF]$/, '');
        for (const match of bounded.matchAll(ctx.preserve || ctx.keepNewlines
            ? /\r\n|[\r\n]|[^\r\n]+/g : /[\s\S]+/g)) {
            if (remaining <= 0) break;
            if (/^[\r\n]/.test(match[0]) && (ctx.preserve || ctx.keepNewlines)) {
                if (ctx.block === previous) pending += '\n';
                trailingSpace = false;
                continue;
            }
            for (const {segment, index} of segmenter.segment(match[0])) {
                if (!spend()) break;
                const isSpace = cssSpace.test(segment);
                if (isSpace && !ctx.preserve &&
                    (ctx.block !== previous || trailingSpace || pending)) continue;
                const start = match.index + index;
                const measured = measure(node, start, segment.length, ctx, false);
                const {rects, clipped} = measured;
                if (!rects.length) {
                    // Collapsed spaces at a soft wrap still separate words.
                    if (isSpace && previous === ctx.block && !trailingSpace && !pending) pending = ' ';
                    continue;
                }
                if (ctx.clipTarget) {
                    for (const part of graphemes.segment(segment)) {
                        if (!spend()) break;
                        const {rects} = measure(node, start + part.index, part.segment.length, ctx, true);
                        if (rects.length) {
                            append(ctx, part.segment, rects, isSpace);
                            if (isSpace && !ctx.preserve) break;
                        }
                    }
                } else if ((clipped || rects.length > 1) && !isSpace) {
                    splitWrapped(ctx, node, start, graphemes.segment(segment), 0, segment.length, measured);
                } else {
                    appendMeasured(ctx, node, start, segment, rects, isSpace);
                }
            }
        }
    };
    while (remaining > 0 && walker.nextNode() && nodes <= maxNodes) {
        const node = walker.currentNode;
        if (node.nodeType !== Node.TEXT_NODE) {
            if (node.tagName === 'BR' && context(node).visible &&
                previous === contexts.get(node.parentElement).block) {
                // The break belongs to this paragraph, not to its next block.
                pending += '\n';
                trailingSpace = false;
            }
            continue;
        }
        let ctx = contexts.get(node.parentElement);
        const [left, top, right, bottom] = ctx.box;
        if (!ctx.visible || left >= right || top >= bottom) continue;
        const text = node.data;
        const whitespace = cssSpace.test(text);
        if (!text || (whitespace && previous !== ctx.block && !ctx.preserve)) continue;
        if (ctx.layout && !whitespace) {
            // Direct text participates in flex and grid as an anonymous item.
            ctx = {...ctx, layoutItem: layoutItem(ctx.layout, node, ctx.layoutItem)};
        }
        range.selectNodeContents(node);
        const box = range.getBoundingClientRect();
        if (box.right <= left || box.left >= right || box.bottom <= top || box.top >= bottom) {
            if (cssSpace.test(text) && previous === ctx.block && !trailingSpace && !pending) pending = ' ';
            continue;
        }
        if (ctx.clipTarget?.pointerDisabled) {
            const element = ctx.clipTarget.element;
            const style = element.getAttribute('style');
            // Use WebKit's shape hit test without changing the captured page.
            element.style.setProperty('pointer-events', 'auto', 'important');
            try {
                probeText(node, ctx, text);
            } finally {
                if (style === null) element.removeAttribute('style');
                else element.setAttribute('style', style);
            }
        } else {
            probeText(node, ctx, text);
        }
    }

    // A slow pass may skip proportional carets, but keeps the text it collected.
    // A run with ambiguous advances still has its original word geometry.
    remaining = Math.min(remaining, 3500);
    const deadline = performance.now() + 100;
    for (const {node, start, run} of caretRuns) {
        if (remaining <= 0 || performance.now() >= deadline) break;
        const rects = [];
        const [x, y, width, height] = run.rects[0];
        for (const part of graphemes.segment(run.text)) {
            if (!spend() || performance.now() >= deadline) { rects.length = 0; break; }
            range.setStart(node, start + part.index);
            range.setEnd(node, start + part.index + part.segment.length);
            const boxes = range.getClientRects();
            if (boxes.length !== 1 || boxes[0].width <= 0 || boxes[0].y !== y || boxes[0].height !== height) {
                rects.length = 0;
                break;
            }
            rects.push(boxes[0]);
        }
        if (rects.length < 2) continue;
        const rtl = rects[0].left > rects[1].left;
        const advances = [];
        let last = 0;
        for (let i = 1; i < rects.length; i++) {
            const a = rects[i - 1];
            const b = rects[i];
            // Pixel rounding can overlap adjacent boxes. Their edges must
            // still progress in reading order to define a caret between them.
            if (rtl ? a.left <= b.left || a.right <= b.right : a.left >= b.left || a.right >= b.right) break;
            const boundary = rtl ? (a.left + b.right) / 2 : (a.right + b.left) / 2;
            const advance = rtl ? (x + width - boundary) / width : (boundary - x) / width;
            if (advance <= last || advance >= 1) break;
            advances.push(advance);
            last = advance;
        }
        if (advances.length === rects.length - 1) {
            run.carets = {rtl, advances};
        }
    }
    return blocks;
})

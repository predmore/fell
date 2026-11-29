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
    const deadline = performance.now() + 100;
    let remaining = 20000;
    let nodes = 0;
    let previous = null;
    let previousInlineBox = null;
    let block = null;
    let pending = '';
    let trailingSpace = false;
    let tableId = 0;

    const readsAsData = table => {
        let dataRows = 0;
        for (const row of table.rows) {
            if (performance.now() > deadline) return false;
            let filled = 0;
            for (const cell of row.cells) {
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
        const current = {
            box: parent.box, hidden, visible: style.visibility === 'visible' &&
                !transparent(style.color) && !transparent(style.webkitTextFillColor),
            preserve: /^(pre|pre-wrap|break-spaces)$/.test(style.whiteSpace),
            keepNewlines: style.whiteSpace === 'pre-line', rtl: style.direction === 'rtl',
            block: parent.block, inlineBox: parent.inlineBox, quote: parent.quote,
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
        if (inlineBoxes.has(style.display)) {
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
        if (style.clipPath && style.clipPath !== 'none' && !inset) current.clipTarget = element;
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
        quote: 0, list: 0, item: null, table: null, cell: null, clipTarget: null
    };
    if (context(body).hidden) return blocks;
    const walker = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
        acceptNode(node) {
            if (++nodes > 30000 || performance.now() > deadline) return NodeFilter.FILTER_ACCEPT;
            if (node.nodeType === Node.TEXT_NODE) return NodeFilter.FILTER_ACCEPT;
            return context(node).hidden ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
        }
    });
    const marker = item => {
        const style = getComputedStyle(item).listStyleType;
        if (style === 'none') return null;
        const list = item.parentElement;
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
        if (item) markedItems.add(item);
        pending = '';
        trailingSpace = false;
    };
    const append = (ctx, text, rects, isSpace) => {
        if (previous !== ctx.block) newBlock(ctx);
        // Independent inline boxes can touch with no authored space between them.
        const box = ctx.inlineBox;
        if (!isSpace && !ctx.preserve && !pending && box && previousInlineBox &&
            !box.contains(previousInlineBox) && !previousInlineBox.contains(box)) pending = ' ';
        const value = isSpace && !ctx.preserve ? ' ' : text;
        block.runs.push({before: pending, text: value, rects, rtl: ctx.rtl});
        previousInlineBox = isSpace ? null : box;
        pending = '';
        trailingSpace = isSpace && !ctx.preserve;
    };
    const hitsClip = (element, x, y) => {
        if (!element) return true;
        const scroll = x >= window.innerWidth;
        if (scroll) window.scrollTo({left: x - window.innerWidth / 2, behavior: 'instant'});
        const hit = document.elementFromPoint(x - window.scrollX, y);
        if (scroll) window.scrollTo({left: 0, behavior: 'instant'});
        return hit && element.contains(hit);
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
    while (walker.nextNode() && nodes <= 30000 && remaining > 0 && performance.now() < deadline) {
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
        const ctx = contexts.get(node.parentElement);
        const [left, top, right, bottom] = ctx.box;
        if (!ctx.visible || left >= right || top >= bottom) continue;
        const text = node.data;
        if (!text || (cssSpace.test(text) && previous !== ctx.block && !ctx.preserve)) continue;
        range.selectNodeContents(node);
        const box = range.getBoundingClientRect();
        if (box.right <= left || box.left >= right || box.bottom <= top || box.top >= bottom) {
            if (cssSpace.test(text) && previous === ctx.block && !trailingSpace && !pending) pending = ' ';
            continue;
        }
        // Iterate Unicode word boundaries (including scripts without spaces).
        // A limit on the input as well as on the output bounds pathological nodes.
        const bounded = text.slice(0, 65536).replace(/[\uD800-\uDBFF]$/, '');
        for (const match of bounded.matchAll(ctx.preserve || ctx.keepNewlines
            ? /\r\n|[\r\n]|[^\r\n]+/g : /[\s\S]+/g)) {
            if (remaining <= 0 || performance.now() > deadline) break;
            if (/^[\r\n]/.test(match[0]) && (ctx.preserve || ctx.keepNewlines)) {
                if (ctx.block === previous) pending += '\n';
                trailingSpace = false;
                continue;
            }
            for (const {segment, index} of segmenter.segment(match[0])) {
                if (--remaining < 0 || performance.now() > deadline) break;
                const isSpace = cssSpace.test(segment);
                if (isSpace && !ctx.preserve &&
                    (ctx.block !== previous || trailingSpace || pending)) continue;
                const start = match.index + index;
                const {rects, clipped} = measure(node, start, segment.length, ctx, false);
                if (!rects.length) {
                    // Collapsed spaces at a soft wrap still separate words.
                    if (isSpace && previous === ctx.block && !trailingSpace && !pending) pending = ' ';
                    continue;
                }
                if ((ctx.clipTarget || clipped || rects.length > 1) && !isSpace) {
                    for (const part of graphemes.segment(segment)) {
                        if (--remaining < 0 || performance.now() > deadline) break;
                        const {rects} = measure(node, start + part.index, part.segment.length, ctx, true);
                        if (rects.length) append(ctx, part.segment, rects, false);
                    }
                } else {
                    append(ctx, segment, rects, isSpace);
                }
            }
        }
    }
    return blocks;
})

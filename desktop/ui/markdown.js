// Markdown, escaped first and formatted second.
//
// The window renders what the model wrote, and a model's reply is untrusted input: every
// character is HTML-escaped before a single tag is added, so nothing in a reply can open a tag,
// a script or an attribute. Links are limited to http(s). This is the whole renderer — the
// TUI's markdown is line-based too, and the two are meant to look alike.

export function escapeHtml(s) {
  return String(s)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

// Inline formatting on already-escaped text. Code spans are held aside first so that
// `**` inside them is not bold.
function inline(escaped) {
  const spans = [];
  let s = escaped.replace(/`([^`\n]+)`/g, (_, code) => {
    spans.push(`<code>${code}</code>`);
    return `\u0000${spans.length - 1}\u0000`;
  });
  s = s.replace(/\[([^\]\n]+)\]\((https?:\/\/[^\s)]+)\)/g, (_, text, url) =>
    `<a href="${url.replaceAll('"', '%22')}" target="_blank" rel="noopener noreferrer">${text}</a>`);
  s = s.replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>');
  s = s.replace(/(^|[\s(])\*([^*\n]+)\*(?=[\s).,;:!?]|$)/g, '$1<em>$2</em>');
  s = s.replace(/\u0000(\d+)\u0000/g, (_, i) => spans[Number(i)]);
  return s;
}

function tableRow(line) {
  return line.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map((c) => c.trim());
}

function isSeparator(line) {
  const cells = tableRow(line);
  return cells.length > 0 && cells.every((c) => /^:?-{2,}:?$/.test(c));
}

export function renderMarkdown(text) {
  const lines = String(text ?? '').split('\n');
  const out = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    // fenced code: the fence line and everything to the closing fence, verbatim
    if (/^```/.test(trimmed)) {
      const lang = trimmed.slice(3).trim();
      const body = [];
      i += 1;
      while (i < lines.length && !/^```/.test(lines[i].trim())) {
        body.push(lines[i]);
        i += 1;
      }
      i += 1; // the closing fence (or the end)
      const cls = lang ? ` class="lang-${escapeHtml(lang)}"` : '';
      out.push(`<pre><code${cls}>${escapeHtml(body.join('\n'))}</code></pre>`);
      continue;
    }

    // a table: a header row, a separator row, then body rows
    if (/^\|/.test(trimmed) && i + 1 < lines.length && isSeparator(lines[i + 1])) {
      const head = tableRow(line);
      i += 2;
      const rows = [];
      while (i < lines.length && /^\|/.test(lines[i].trim())) {
        rows.push(tableRow(lines[i]));
        i += 1;
      }
      const th = head.map((c) => `<th>${inline(escapeHtml(c))}</th>`).join('');
      const tr = rows
        .map((r) => `<tr>${r.map((c) => `<td>${inline(escapeHtml(c))}</td>`).join('')}</tr>`)
        .join('');
      out.push(`<table><thead><tr>${th}</tr></thead><tbody>${tr}</tbody></table>`);
      continue;
    }

    // heading
    const h = /^(#{1,4})\s+(.*)$/.exec(trimmed);
    if (h) {
      const level = Math.min(h[1].length + 2, 6);
      out.push(`<h${level}>${inline(escapeHtml(h[2]))}</h${level}>`);
      i += 1;
      continue;
    }

    // a list: consecutive -/*/1. lines of the same kind
    if (/^([-*]|\d+[.)])\s+/.test(trimmed)) {
      const ordered = /^\d+[.)]/.test(trimmed);
      const items = [];
      while (i < lines.length && /^([-*]|\d+[.)])\s+/.test(lines[i].trim())) {
        items.push(lines[i].trim().replace(/^([-*]|\d+[.)])\s+/, ''));
        i += 1;
      }
      const tag = ordered ? 'ol' : 'ul';
      out.push(`<${tag}>${items.map((it) => `<li>${inline(escapeHtml(it))}</li>`).join('')}</${tag}>`);
      continue;
    }

    // blockquote: consecutive > lines
    if (/^>/.test(trimmed)) {
      const quote = [];
      while (i < lines.length && /^>/.test(lines[i].trim())) {
        quote.push(lines[i].trim().replace(/^>\s?/, ''));
        i += 1;
      }
      out.push(`<blockquote>${inline(escapeHtml(quote.join('\n'))).replaceAll('\n', '<br>')}</blockquote>`);
      continue;
    }

    // blank line: block boundary
    if (trimmed === '') {
      i += 1;
      continue;
    }

    // a paragraph: up to the next blank line or block start
    const para = [];
    while (i < lines.length) {
      const l = lines[i];
      const t = l.trim();
      if (t === '' || /^```/.test(t) || /^#{1,4}\s/.test(t) || /^([-*]|\d+[.)])\s+/.test(t) || /^>/.test(t) || /^\|/.test(t)) {
        break;
      }
      para.push(l);
      i += 1;
    }
    out.push(`<p>${inline(escapeHtml(para.join('\n'))).replaceAll('\n', '<br>')}</p>`);
  }
  return out.join('\n');
}

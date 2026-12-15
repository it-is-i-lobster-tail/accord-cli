// A small YAML emitter for exactly Accord's plan, selector and projects
// files. Parsing is always done by the server; this only writes.
//
// Output style follows docs/PLANS.md: block mappings, `- ` sequences of
// mappings, flow lists for short scalar lists, `|` block scalars for
// multi-line text, and keys in the documented order.

const DIFFS = ['default', 'trivial', 'small', 'medium', 'large'];

const ORDERS = {
  plan: ['version', 'name', 'description', 'use_when', 'acceptance', 'defaults', 'kinds', 'agents', 'phases', 'manager'],
  kind: ['description', 'produces', 'instructions', 'check_instructions', 'network'],
  defaults: ['questions', 'on_attempts_exhausted', 'max_interface_requests'],
  agent: ['description', 'instructions', 'profile', 'tools', 'tools_deny', 'skills', 'network'],
  profile: DIFFS,
  phase: ['id', 'kind', 'agent', 'optional', 'handoff', 'inputs', 'outputs', 'tools', 'tools_deny', 'skills', 'talk_to', 'questions',
    'check', 'human', 'max_correction_rounds', 'on_no_accord', 'on_attempts_exhausted', 'max_interface_requests'],
  check: ['agent', 'independent_provider', 'max_rounds', 'on_no_accord', 'tools', 'tools_deny', 'handoff', 'inputs'],
  human: ['approve', 'when'],
  field: ['type', 'required', 'description', 'values', 'min', 'max', 'max_len', 'pattern', 'exists', 'of', 'min_items', 'max_items', 'fields'],
  talk: ['phase', 'human', 'when', 'max'],
  manager: ['enabled', 'agent', 'can', 'max_turns'],
  selector: ['version', 'mode', 'default_plan', 'default_difficulty', 'agent', 'confirm', 'agent_levels', 'may_skip_optional', 'rules'],
  selectorAgent: ['profile', 'instructions'],
  rules: DIFFS.slice(1),
  rule: ['plan', 'skip'],
  projects: ['version', 'projects'],
  project: ['name', 'repo', 'plan', 'difficulty', 'skip_phases', 'selector', 'notes'],
};

/** Whether the rest of a path below `outputs.<name>` is still a field declaration (`of`, `fields.<name>`). */
function isFieldPath(rest) {
  let i = 0;
  while (i < rest.length) {
    if (rest[i] === 'of') i += 1;
    else if (rest[i] === 'fields' && i + 1 < rest.length) i += 2;
    else return false;
  }
  return true;
}

/** What a path is, for key order and style. `path` mixes keys and indexes. */
function shapeOf(doc, path) {
  const p = path.map((s) => (typeof s === 'number' ? '#' : s));
  const at = (...xs) => p.length === xs.length && xs.every((x, i) => x === '*' || x === p[i]);
  if (doc === 'plan') {
    if (p.length === 0) return { order: ORDERS.plan, blankBefore: ['acceptance', 'defaults', 'kinds', 'agents', 'phases', 'manager'] };
    if (p[0] === 'phases' && p[1] === '#' && p[2] === 'outputs' && p.length >= 4 && isFieldPath(p.slice(4))) return { order: ORDERS.field, flow: true };
    if (at('phases', '#', 'talk_to', '#')) return { order: ORDERS.talk, flow: true };
    if (at('phases', '#', 'on_no_accord') || at('phases', '#', 'check', 'on_no_accord')) return { flowSeq: true };
    if (at('phases', '#', 'on_no_accord', '#') || at('phases', '#', 'check', 'on_no_accord', '#')) return { flow: true };
    if (at('phases', '#', 'human', 'when', '#', 'output')) return { flow: true };
    if (at('manager')) return { order: ORDERS.manager };
    if (at('manager', 'can')) return { flowSeq: true };
    if (at('manager', 'can', '#')) return { flow: true };
    if (at('kinds', '*')) return { order: ORDERS.kind };
    if (at('kinds')) return { blankBetween: true };
    if (at('defaults')) return { order: ORDERS.defaults };
    if (at('agents', '*')) return { order: ORDERS.agent };
    if (at('agents', '*', 'profile')) return { order: ORDERS.profile };
    if (at('phases', '#')) return { order: ORDERS.phase };
    if (at('phases', '#', 'check')) return { order: ORDERS.check };
    if (at('phases', '#', 'human')) return { order: ORDERS.human };
    if (at('agents')) return { blankBetween: true };
    return {};
  }
  // Selector fields may sit at the root (selector.yaml) or under a project.
  const sel = doc === 'selector' ? p : (p[0] === 'projects' && p[1] === '#' && p[2] === 'selector' ? p.slice(3) : null);
  if (doc === 'projects') {
    if (p.length === 0) return { order: ORDERS.projects, blankBefore: ['projects'] };
    if (at('projects', '#')) return { order: ORDERS.project };
  }
  if (sel) {
    const s = (...xs) => sel.length === xs.length && xs.every((x, i) => x === '*' || x === sel[i]);
    if (sel.length === 0) return { order: ORDERS.selector };
    if (s('agent')) return { order: ORDERS.selectorAgent };
    if (s('rules')) return { order: ORDERS.rules };
    if (s('rules', '*')) return { order: ORDERS.rule, flow: true };
  }
  return {};
}

const RESERVED = /^(true|false|yes|no|on|off|y|n|null|~)$/i;
const NUMBERISH = /^[-+]?(\d|\.\d|\.(inf|nan)$|0x|0o)/i;

/** Whether a string must be quoted to stay a string. */
export function needsQuotes(s, inFlow = false) {
  if (s === '') return true;
  if (s !== s.trim()) return true;
  if (RESERVED.test(s) || NUMBERISH.test(s)) return true;
  if (/[\u0000-\u001f\u007f\u0085\u2028\u2029]/.test(s)) return true;
  if (/^[-?:,[\]{}#&*!|>'"%@`]/.test(s)) return true;
  if (/: |:$| #/.test(s)) return true;
  if (inFlow && /[,[\]{}]/.test(s)) return true;
  return false;
}

function quote(s) {
  // JSON string escapes are valid YAML double-quoted escapes.
  return JSON.stringify(s);
}

export function scalar(v, inFlow = false) {
  if (v === null || v === undefined) return 'null';
  if (typeof v === 'boolean') return v ? 'true' : 'false';
  if (typeof v === 'number') return Number.isFinite(v) ? String(v) : quote(String(v));
  const s = String(v);
  return needsQuotes(s, inFlow) ? quote(s) : s;
}

function key(k) {
  return /^[A-Za-z_][A-Za-z0-9_.-]*$/.test(k) && !RESERVED.test(k) ? k : quote(k);
}

const isScalar = (v) => v === null || ['string', 'number', 'boolean'].includes(typeof v);
const isPlainObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);

/** Block scalar lines for a multi-line string, or null when it must be quoted. */
function blockScalar(s, indent) {
  if (!s.includes('\n') || /[\r\u0000-\u0008\u000b-\u001f\u007f]/.test(s)) return null;
  if (/\n\n$/.test(s) || /^[ \t]/.test(s) || /^\s*$/.test(s)) return null;
  const chomp = s.endsWith('\n') ? '' : '-';
  const body = s.endsWith('\n') ? s.slice(0, -1) : s;
  const pad = ' '.repeat(indent);
  return { header: `|${chomp}`, lines: body.split('\n').map((l) => (l === '' ? '' : pad + l)) };
}

function flowList(arr) {
  return `[${arr.map((v) => scalar(v, true)).join(', ')}]`;
}

/** A flow sequence of scalars and flat maps (`[{consult: design}, ask_human]`), or null. */
function flowSeq(doc, path, arr) {
  const parts = [];
  for (let i = 0; i < arr.length; i += 1) {
    const v = arr[i];
    if (isScalar(v) && !String(v).includes('\n')) parts.push(scalar(v, true));
    else if (isPlainObject(v)) {
      const f = flowMap(v, shapeOf(doc, path.concat(i)).order);
      if (!f) return null;
      parts.push(f);
    } else return null;
  }
  return `[${parts.join(', ')}]`;
}

function flowMap(obj, order) {
  const parts = [];
  for (const k of orderedKeys(obj, order)) {
    const v = obj[k];
    if (v === undefined) continue;
    if (Array.isArray(v)) {
      if (!v.every((x) => isScalar(x) && !String(x).includes('\n'))) return null;
      parts.push(`${key(k)}: ${flowList(v)}`);
    } else if (isScalar(v) && !String(v).includes('\n')) {
      parts.push(`${key(k)}: ${scalar(v, true)}`);
    } else {
      return null;
    }
  }
  return `{${parts.join(', ')}}`;
}

function orderedKeys(obj, order) {
  const keys = Object.keys(obj).filter((k) => obj[k] !== undefined);
  if (!order) return keys;
  const known = order.filter((k) => keys.includes(k));
  return known.concat(keys.filter((k) => !order.includes(k)));
}

function emitValueAfterKey(doc, path, v, indent, out, prefix) {
  // `prefix` is "key:" already indented.
  if (isScalar(v)) {
    if (typeof v === 'string') {
      const block = blockScalar(v, indent + 2);
      if (block) {
        out.push(`${prefix} ${block.header}`);
        out.push(...block.lines);
        return;
      }
    }
    out.push(`${prefix} ${scalar(v)}`);
    return;
  }
  if (Array.isArray(v)) {
    if (v.length === 0) {
      out.push(`${prefix} []`);
      return;
    }
    if (v.every((x) => isScalar(x) && !String(x).includes('\n'))) {
      const flow = flowList(v);
      if (prefix.length + flow.length < 88) {
        out.push(`${prefix} ${flow}`);
        return;
      }
    } else if (shapeOf(doc, path).flowSeq) {
      const flow = flowSeq(doc, path, v);
      if (flow && prefix.length + flow.length < 88) {
        out.push(`${prefix} ${flow}`);
        return;
      }
    }
    out.push(prefix);
    emitSeq(doc, path, v, indent + 2, out);
    return;
  }
  const shape = shapeOf(doc, path);
  const keys = orderedKeys(v, shape.order);
  if (keys.length === 0) {
    out.push(`${prefix} {}`);
    return;
  }
  if (shape.flow) {
    const flow = flowMap(v, shape.order);
    if (flow && prefix.length + flow.length < 88) {
      out.push(`${prefix} ${flow}`);
      return;
    }
  }
  out.push(prefix);
  emitMap(doc, path, v, indent + 2, out);
}

function emitMap(doc, path, obj, indent, out) {
  const shape = shapeOf(doc, path);
  const pad = ' '.repeat(indent);
  let first = true;
  for (const k of orderedKeys(obj, shape.order)) {
    const v = obj[k];
    if (!first && ((shape.blankBefore && shape.blankBefore.includes(k)) || shape.blankBetween)) out.push('');
    first = false;
    emitValueAfterKey(doc, path.concat(k), v, indent, out, `${pad}${key(k)}:`);
  }
}

function emitSeq(doc, path, arr, indent, out) {
  const pad = ' '.repeat(indent);
  arr.forEach((item, i) => {
    const p = path.concat(i);
    const itemShape = isPlainObject(item) && Object.keys(item).length ? shapeOf(doc, p) : null;
    const itemFlow = itemShape && itemShape.flow ? flowMap(item, itemShape.order) : null;
    if (itemFlow && pad.length + 2 + itemFlow.length < 88) {
      out.push(`${pad}- ${itemFlow}`);
    } else if (isPlainObject(item) && Object.keys(item).length) {
      const lines = [];
      emitMap(doc, p, item, indent + 2, lines);
      // Put the first entry on the dash line.
      lines[0] = `${pad}- ${lines[0].slice(indent + 2)}`;
      out.push(...lines);
    } else if (Array.isArray(item)) {
      if (item.every(isScalar)) out.push(`${pad}- ${flowList(item)}`);
      else {
        out.push(`${pad}-`);
        emitSeq(doc, p, item, indent + 2, out);
      }
    } else if (isPlainObject(item)) {
      out.push(`${pad}- {}`);
    } else if (typeof item === 'string' && blockScalar(item, indent + 2)) {
      const block = blockScalar(item, indent + 2);
      out.push(`${pad}- ${block.header}`, ...block.lines);
    } else {
      out.push(`${pad}- ${scalar(item)}`);
    }
  });
}

/** YAML text for `value`, a document of kind `doc` (plan | selector | projects). */
export function emit(doc, value) {
  const out = [];
  if (isPlainObject(value)) emitMap(doc, [], value, 0, out);
  else if (Array.isArray(value)) emitSeq(doc, [], value, 0, out);
  else out.push(scalar(value));
  return `${out.join('\n')}\n`;
}

/** Number of comment lines (best effort: `#` at line start or after a space outside quotes). */
export function countComments(yaml) {
  let n = 0;
  let inBlock = -1;
  for (const raw of yaml.split('\n')) {
    const indent = raw.length - raw.trimStart().length;
    const line = raw.trim();
    if (inBlock >= 0) {
      if (line === '' || indent > inBlock) continue;
      inBlock = -1;
    }
    if (line.startsWith('#')) { n += 1; continue; }
    let quote = '';
    for (let i = 0; i < line.length; i += 1) {
      const c = line[i];
      if (quote) {
        if (c === '\\' && quote === '"') i += 1;
        else if (c === quote) quote = '';
      } else if (c === '"' || c === "'") {
        if (i === 0 || /[\s:[{,-]/.test(line[i - 1])) quote = c;
      } else if (c === '#' && /\s/.test(line[i - 1] || '')) {
        n += 1;
        break;
      }
    }
    if (/:\s*[|>][-+0-9]*\s*(#.*)?$/.test(line) || /^-\s*[|>][-+0-9]*\s*$/.test(line)) inBlock = indent;
  }
  return n;
}

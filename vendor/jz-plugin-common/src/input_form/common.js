const STRINGS = {
  title: 'Complete missing answers',
  intro: '{form} needs a few more answers. Fill in what you know, then press Send.',
  intro_generic: 'This form needs a few more answers. Fill in what you know, then press Send.',
  intro_skip: 'Leave blank anything you don\'t have — you can complete it on {target}.',
  progress: 'Required answers: {done} of {total}',
  required: 'Required',
  optional: 'Optional',
  choose: 'Choose an answer',
  yes: 'Yes',
  no: 'No',
  skip: 'Skip — complete on {target}',
  skipped_note: 'Left for {target}.',
  undo: 'Undo',
  already: 'Already provided ({n})',
  row: 'Row {n}',
  group_row: '{name} · row {n}',
  other: 'Other answers',
  needed: 'Needed because: {reason}',
  left_out: 'Your earlier answer will be left out: {reason}',
  err_required_skippable: 'Answer this, or skip it to complete on {target}.',
  err_required: 'Please answer this.',
  err_invalid: 'Please check this answer.',
  summary: '{n} answers still need attention',
  summary_one: '1 answer still needs attention',
  blocked: 'Some existing information must be corrected by your agent:',
  blank_title: '{n} required answers are blank',
  blank_title_one: '1 required answer is blank',
  bulk_skip: 'Leave these {n} for {target} and send',
  bulk_skip_one: 'Leave it for {target} and send',
  send: 'Send',
  sending: 'Sending…',
  sent_title: 'Sent',
  sent_body: 'Your answers were sent. You can close this page and return to your agent.',
  sent_counts: 'Answered: {answered} · Left for {target}: {skipped} · Complete by hand: {manual}',
  sent_counts_without_skip: 'Answered: {answered}',
  manual: 'To complete by hand on {target}',
  manual_without_skip: 'To complete by hand',
  expires: 'This page works until {time}.',
  expired: 'This page is no longer available. Ask your agent for a new link.',
  failure: 'Could not reach {product} right now ({code}). Try again.',
  followup_one: 'A follow-up question appeared below.',
  followup: '{n} follow-up questions appeared below.',
  copy: 'Copy',
  copied: 'Copied',
  paste_note: 'If nothing was sent automatically, copy this and paste it into the chat.',
  json_label: 'Completed answers JSON',
  next: 'Next',
  back: 'Back',
  step_of: 'Step {n} of {total}: {title}',
  completed: '(completed)',
  add_row: 'Add another {item}',
  add_first_row: 'Add {item}',
  remove_row: 'Remove {item} {n}',
  row_legend: '{item} {n}',
  row_added: '{item} {n} added.',
  row_removed: '{item} removed.',
  rows_required: 'Add at least one {item}.',
  not_provided: 'Not provided',
  choose_listed: 'Choose one of the listed options.',
  step_announce: 'Step {n} of {total}: {title}.',
  choose_all: 'Select all that apply.',
  choose_one: 'Choose one.',
  clear_choice: 'Clear selection'
};

function t(key, vars) {
  let source = STRINGS[key] || key;
  if (key === 'sent_counts' && !model.skip_target) source = STRINGS.sent_counts_without_skip;
  if (key === 'manual' && !model.skip_target) source = STRINGS.manual_without_skip;
  let result = source;
  if (vars) {
    for (const [name, value] of Object.entries(vars)) {
      result = result.split('{' + name + '}').join(value === undefined || value === null ? '' : String(value));
    }
  }
  return result;
}

const root = document.getElementById('jzf-root');
root.addEventListener('submit', event => event.preventDefault());
let model = JSON.parse(document.getElementById('jzf-model').textContent);
const titleEl = root.querySelector('#jzf-title');
const introEl = root.querySelector('#jzf-intro');
const progressEl = root.querySelector('#jzf-progress');
const expiresEl = root.querySelector('#jzf-expires');
const summaryEl = root.querySelector('#jzf-summary');
const manualEl = root.querySelector('#jzf-manual');
const sendButton = root.querySelector('#jzf-send');
const resultEl = root.querySelector('#jzf-result');
const liveEl = root.querySelector('#jzf-live');
const formEl = () => root.querySelector('#jzf-form');

let revision = 0;
let busy = false;
let hasUnsentChanges = false;
let draftValues = new Map();
let skippedSet = new Set();
let editedSinceModel = new Set();
let fieldState = new Map();
let fieldUI = new Map();
let groupUI = [];
let groupUIByKey = new Map();
let groupsByKey = new Map();
let fieldOrder = new Map();
let renderedContextKeys = new Set();
let renderForm = null;
let onFieldChangedHook = null;
let onSkipAll = null;
// Errors appear only after the person changed a field or pressed Send.
const interacted = new Set();
let announceTimer = null;
let compoundUIByKey = new Map();
let answeredByGroup = new Map();
let answeredPlaced = new Set();

function announce(text) {
  if (!liveEl) return;
  clearTimeout(announceTimer);
  liveEl.textContent = '';
  // Let the screen reader finish the newly focused control first.
  announceTimer = setTimeout(() => { liveEl.textContent = text; }, 500);
}

function valueToRaw(value) {
  if (value === null || value === undefined) return '';
  if (typeof value === 'boolean') return value ? 'true' : 'false';
  // A rows answer is an array of row objects; keep it as raw cell strings.
  if (Array.isArray(value)) {
    return value.map(row => (row && typeof row === 'object' && !Array.isArray(row)
      ? Object.fromEntries(Object.entries(row).map(([key, cell]) => [key, valueToRaw(cell)]))
      : {}));
  }
  return String(value);
}

function hasCurrentValue(field) {
  const current = field.current;
  if (current === null || current === undefined) return false;
  if (typeof current === 'string') return current.trim() !== '';
  if (Array.isArray(current)) return current.length > 0;
  if (typeof current === 'object') return Object.keys(current).length > 0;
  return true;
}

function isBlankRaw(raw, kind) {
  if (kind === 'yes_no') return raw !== 'true' && raw !== 'false';
  return raw === undefined || raw === null || String(raw).trim() === '';
}

function normalizeNotIn(value) {
  return String(value).toLowerCase().replace(/-/g, ' ').trim().replace(/\s+/g, ' ');
}

function rawForField(field) {
  if (draftValues.has(field.path)) return draftValues.get(field.path);
  return valueToRaw(field.current);
}

const optionLookups = new WeakMap();

function collapseSpace(text) {
  return String(text).toLowerCase().replace(/\s+/g, ' ').trim();
}

function optionLookup(field) {
  const values = field.control && field.control.values;
  if (!Array.isArray(values)) return { exact: new Set(), folded: new Map(), texts: [], partial: new Map() };
  let lookup = optionLookups.get(values);
  if (!lookup) {
    lookup = { exact: new Set(), folded: new Map(), texts: [], partial: new Map() };
    for (const value of values) {
      const text = String(value);
      const key = text.trim().toLowerCase();
      lookup.exact.add(text);
      lookup.folded.set(key, lookup.folded.has(key) ? null : text);
      lookup.texts.push({ text, plain: collapseSpace(text) });
    }
    optionLookups.set(values, lookup);
  }
  return lookup;
}

// True when `typed` occurs in `plain` at the start of the text or right after a non-alphanumeric character.
function startsWord(plain, typed) {
  let at = plain.indexOf(typed);
  while (at >= 0) {
    if (at === 0 || !/[\p{L}\p{N}]/u.test(plain[at - 1])) return true;
    at = plain.indexOf(typed, at + 1);
  }
  return false;
}

// The single option that holds the typed text (2+ characters) at a word start; null when none or several.
function partialOption(lookup, raw) {
  const typed = collapseSpace(raw);
  if (typed.length < 2) return null;
  if (lookup.partial.has(typed)) return lookup.partial.get(typed);
  let hit = null;
  let count = 0;
  for (const option of lookup.texts) {
    if (!startsWord(option.plain, typed)) continue;
    count++;
    hit = option.text;
    if (count > 1) break;
  }
  const result = count === 1 ? hit : null;
  lookup.partial.set(typed, result);
  return result;
}

// Canonical option text for a typed value: an exact match, else the single
// case-insensitive match, else the single option containing the text at a word start.
// null when the text names no option (or several).
function canonicalOption(field, raw) {
  const text = String(raw);
  const lookup = optionLookup(field);
  if (lookup.exact.has(text)) return text;
  const hit = lookup.folded.get(text.trim().toLowerCase());
  if (typeof hit === 'string') return hit;
  if (hit === null) return null;
  return partialOption(lookup, text);
}

function readUIRaw(ui) {
  if (ui.radios) {
    const checked = ui.radios.find(radio => radio.checked);
    return checked ? checked.value : '';
  }
  if (ui.control && (ui.control.type === 'checkbox' || ui.control.type === 'radio')) {
    return ui.control.checked ? 'true' : '';
  }
  return ui.control ? ui.control.value : '';
}

function readDomRaw(field) {
  const ui = fieldUI.get(field.path);
  if (!ui) return rawForField(field);
  // A rows field reads as answered once any of its rows has been started.
  if (ui.rows) return rowsStarted(ui) ? 'rows' : '';
  return readUIRaw(ui);
}

function stateOf(path, fieldMap, visMap) {
  const field = fieldMap.get(path);
  if (field) {
    if (!visMap.get(path)) return { blank: true, cmp: null };
    const state = fieldState.get(path);
    const kind = field.control ? field.control.kind : 'text';
    if (skippedSet.has(path) && field.skippable && !(state && state.requiredByRule)) {
      return { blank: true, cmp: null };
    }
    const raw = readDomRaw(field);
    if (isBlankRaw(raw, kind)) return { blank: true, cmp: null };
    if (kind === 'rows') return { blank: false, cmp: null };
    if (kind === 'yes_no') return { blank: false, cmp: raw };
    if (kind === 'number') {
      return { blank: false, cmp: String(Number(String(raw).trim())) };
    }
    if (kind === 'select') {
      const option = canonicalOption(field, raw);
      return { blank: false, cmp: option === null ? String(raw) : option };
    }
    return { blank: false, cmp: String(raw) };
  }
  const known = model.known && model.known[path];
  if (known) {
    return {
      blank: Boolean(known.blank),
      cmp: known.cmp === undefined ? null : known.cmp
    };
  }
  return { blank: true, cmp: null };
}

function ruleHolds(rule, fieldMap, visMap) {
  const state = stateOf(rule.when_field, fieldMap, visMap);
  if (rule.is === 'present') return !state.blank;
  if (rule.is === 'absent') return state.blank;
  if (Array.isArray(rule.not_in)) {
    if (state.cmp === null) return true;
    const normalized = normalizeNotIn(state.cmp);
    return !rule.not_in.some(item => normalizeNotIn(item) === normalized);
  }
  if (rule.equals !== undefined && rule.equals !== null) {
    return state.cmp === String(rule.equals);
  }
  return false;
}

function computeFixpoint() {
  const fields = Array.isArray(model.fields) ? model.fields : [];
  const rules = Array.isArray(model.rules) ? model.rules : [];
  const fieldMap = new Map(fields.map(field => [field.path, field]));
  let visibleMap = new Map(fields.map(field => [field.path, !field.candidate]));

  for (let pass = 0; pass < 8; pass++) {
    const nextVisible = new Map();
    let changed = false;
    for (const field of fields) {
      let hasRequiredRule = false;
      let hasShownRule = false;
      let shownRuleHolds = false;
      let hasForbiddenRule = field.reason === 'forbidden'
        && !rules.some(rule => rule.field === field.path && rule.effect === 'forbidden');
      for (const rule of rules) {
        if (rule.field !== field.path) continue;
        if (rule.effect === 'shown') hasShownRule = true;
        if (!ruleHolds(rule, fieldMap, visibleMap)) continue;
        if (rule.effect === 'required') hasRequiredRule = true;
        else if (rule.effect === 'shown') shownRuleHolds = true;
        else if (rule.effect === 'forbidden') hasForbiddenRule = true;
      }
      let visible;
      if (field.candidate) {
        visible = hasRequiredRule && !hasForbiddenRule;
      } else {
        // Asked only while its gate is open and the field it follows is asked,
        // unless it is required, already answered or invalid.
        const gate = !hasShownRule || shownRuleHolds || hasRequiredRule;
        const follows = field.follows;
        const follow = !follows || !fieldMap.has(follows) || Boolean(visibleMap.get(follows));
        const keep = field.required === true || hasCurrentValue(field) || field.reason === 'invalid';
        visible = !hasForbiddenRule && (keep || (gate && follow));
      }
      nextVisible.set(field.path, visible);
      if (visible !== visibleMap.get(field.path)) changed = true;
    }
    visibleMap = nextVisible;
    if (!changed) break;
  }

  const nextState = new Map();
  for (const field of fields) {
    let requiredRule = null;
    let forbiddenRule = field.reason === 'forbidden'
      && !rules.some(rule => rule.field === field.path && rule.effect === 'forbidden')
      ? { explain: field.message || '' } : null;
    for (const rule of rules) {
      if (rule.field !== field.path || !ruleHolds(rule, fieldMap, visibleMap)) continue;
      if (rule.effect === 'required' && !requiredRule) requiredRule = rule;
      else if (rule.effect === 'forbidden' && !forbiddenRule) forbiddenRule = rule;
    }
    const visible = Boolean(visibleMap.get(field.path));
    const forbiddenLeftOut = !field.candidate && Boolean(forbiddenRule) && hasCurrentValue(field);
    const required = visible && (Boolean(field.required) || Boolean(requiredRule));
    const skippable = visible && Boolean(field.skippable) && !requiredRule && Boolean(model.skip_target);
    let neededReason = '';
    if (visible) {
      if (requiredRule) neededReason = requiredRule.explain || field.message || '';
      else if (field.reason === 'conditionally_required') neededReason = field.message || '';
    }
    const leftOutReason = forbiddenLeftOut
      ? ((forbiddenRule && forbiddenRule.explain) || field.message || '') : '';
    nextState.set(field.path, {
      visible,
      forbiddenLeftOut,
      required,
      requiredByRule: Boolean(requiredRule),
      skippable,
      neededReason,
      leftOutReason
    });
  }
  fieldState = nextState;
}

function unitOrder(unit) {
  if (unit.dataset.compound !== undefined) {
    const compound = compoundUIByKey.get(unit.dataset.compound);
    return compound ? compound.order : Number.MAX_SAFE_INTEGER;
  }
  return fieldOrder.get(unit.dataset.path) ?? Number.MAX_SAFE_INTEGER;
}

function appendOrdered(container, unit) {
  const order = unitOrder(unit);
  for (const existing of container.children) {
    if (existing === unit || !existing.classList.contains('jzf-unit')) continue;
    if (unitOrder(existing) > order) {
      container.insertBefore(unit, existing);
      return;
    }
  }
  container.append(unit);
}

function contextMarkup(group, key) {
  const context = Array.isArray(group && group.context) ? group.context : [];
  if (!context.length || renderedContextKeys.has(key)) return null;
  renderedContextKeys.add(key);
  const box = document.createElement('div');
  box.className = 'jzf-context';
  const title = document.createElement('div');
  title.className = 'jzf-context-title';
  title.textContent = t('already', { n: context.length });
  const list = document.createElement('dl');
  list.className = 'jzf-context-list';
  for (const item of context) {
    const term = document.createElement('dt');
    term.textContent = item.row !== null && item.row !== undefined
      ? t('row', { n: item.row }) : (item.label || '');
    const value = document.createElement('dd');
    value.textContent = item.value === null || item.value === undefined
      ? '' : typeof item.value === 'boolean' ? (item.value ? t('yes') : t('no')) : String(item.value);
    list.append(term, value);
  }
  box.append(title, list);
  return box;
}

function answeredText(value) {
  if (value === null || value === undefined || value === '') return t('not_provided');
  if (typeof value === 'boolean') return value ? t('yes') : t('no');
  return String(value);
}

// Fill-missing mode: answers that are already on file, collapsed.
function answeredDetails(summaryText, entries) {
  const details = document.createElement('details');
  details.className = 'jzf-answered';
  const summary = document.createElement('summary');
  summary.textContent = summaryText;
  const list = document.createElement('dl');
  for (const entry of entries) {
    const term = document.createElement('dt');
    term.textContent = entry.label || entry.path || '';
    const value = document.createElement('dd');
    value.textContent = answeredText(entry.value);
    list.append(term, value);
  }
  details.append(summary, list);
  return details;
}

function groupTitle(group, key) {
  if (!key || !group || !group.name) return t('other');
  if (group.row !== null && group.row !== undefined) {
    return t('group_row', { name: group.name, n: group.row });
  }
  return group.name;
}

function addGroupFieldset(parent, group, key, subgroup) {
  const fieldset = document.createElement('fieldset');
  fieldset.className = subgroup ? 'jzf-group jzf-subgroup' : 'jzf-group';
  const legend = document.createElement('legend');
  legend.textContent = groupTitle(group, key);
  fieldset.append(legend);
  const answered = !subgroup ? answeredByGroup.get(key) : null;
  if (answered && answered.length) {
    fieldset.append(answeredDetails(t('already', { n: answered.length }), answered));
    answeredPlaced.add(key);
  }
  const context = contextMarkup(group, key);
  if (context) fieldset.append(context);
  parent.append(fieldset);
  groupUI.push({
    fieldset,
    hasContext: Boolean(group && Array.isArray(group.context) && group.context.length)
      || Boolean(answered && answered.length),
    topLevel: !subgroup
  });
  return fieldset;
}

function ensureTopGroup(key, form) {
  let group = groupUIByKey.get(key);
  if (group) return group;
  const definition = groupsByKey.get(key) || { key, name: key, row: null, context: [] };
  const fieldset = addGroupFieldset(form, definition, key, false);
  group = { fieldset, key };
  groupUIByKey.set(key, group);
  return group;
}

function placeUnit(childPath, parentPath) {
  const childUI = fieldUI.get(childPath);
  if (!childUI) return;
  const childGroup = childUI.field.group || '';
  let destination;
  if (parentPath && parentPath !== childPath && fieldUI.has(parentPath)) {
    const parentUI = fieldUI.get(parentPath);
    destination = parentUI.followups;
    const parentGroup = parentUI.containerGroup || parentUI.field.group || '';
    if (childGroup !== parentGroup) {
      let subgroup = parentUI.subgroups.get(childGroup);
      if (!subgroup) {
        const definition = groupsByKey.get(childGroup) || { key: childGroup, name: childGroup, row: null, context: [] };
        subgroup = addGroupFieldset(parentUI.followups, definition, childGroup, true);
        parentUI.subgroups.set(childGroup, subgroup);
      }
      destination = subgroup;
    }
    childUI.parentPath = parentPath;
  } else {
    const top = ensureTopGroup(childGroup, renderForm);
    destination = top.fieldset;
    childUI.parentPath = null;
  }
  childUI.containerGroup = childGroup;
  appendOrdered(destination, childUI.unit);
}

function setControlAttributes(element, field, describedBy, name) {
  element.name = name || field.path;
  element.required = Boolean(field.required);
  element.setAttribute('aria-describedby', describedBy);
  element.setAttribute('aria-invalid', 'false');
  const constraints = field.constraints || {};
  for (const [key, attribute] of [['pattern', 'pattern'], ['minLength', 'minlength'], ['maxLength', 'maxlength']]) {
    if (constraints[key] !== undefined && constraints[key] !== null) {
      element.setAttribute(attribute, String(constraints[key]));
    }
  }
}

function normalizeKindRaw(field, raw) {
  const kind = field.control ? field.control.kind : 'text';
  if (kind === 'yes_no') {
    if (raw === 'yes' || raw === 'on') return 'true';
    if (raw === 'no') return 'false';
  }
  if (kind === 'checkbox') {
    const values = field.control.values || [];
    return raw === 'true' || (raw !== '' && values.length > 0 && raw === String(values[0])) ? 'true' : '';
  }
  return raw;
}

function normalizedRaw(field) {
  return normalizeKindRaw(field, rawForField(field));
}

function make(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

// Parts that stay narrow in a compound: date parts and phone parts other than the number.
const NARROW_PART = /^(day|month|year|phone type|country code|area code|exchange|last four|extension|ext)\b/i;
const CHOICE_MAX = 5;
const CHOICE_TEXT_MAX = 40;

function displayOf(field) {
  return (field.display && field.display.length) ? field.display : (field.label || field.path);
}

// Reference chip (muted) before the label text.
function labelNodes(field, text) {
  const nodes = [];
  if (field.ref) nodes.push(make('span', 'jzf-ref', field.ref));
  nodes.push(make('span', '', text));
  return nodes;
}

function applyInputHints(control, field, kind) {
  const token = field.autocomplete;
  if (!token) return;
  control.setAttribute('autocomplete', token);
  if (kind !== 'text') return;
  const last = token.split(' ').pop();
  if (last === 'email') {
    control.type = 'email';
    control.setAttribute('inputmode', 'email');
  } else if (last.startsWith('tel')) {
    control.type = 'tel';
    control.setAttribute('inputmode', 'tel');
  }
}

// 'radios' | 'select' | 'datalist': search is opt-in, so long lists remain discoverable.
// Radios only for standalone fields (a compound part or row cell falls back to the list).
function selectPresentation(field, standalone) {
  const values = (field.control && field.control.values) || [];
  const wanted = field.presentation || (field.control && field.control.presentation) || 'auto';
  if (wanted === 'search') return 'datalist';
  if (wanted === 'list') return 'select';
  if (wanted === 'radio') return standalone && values.length > 0 ? 'radios' : 'select';
  if (standalone && values.length > 0 && values.length <= CHOICE_MAX
      && values.every(value => String(value).length <= CHOICE_TEXT_MAX)) return 'radios';
  return 'select';
}

// Builds the label and control for one field, column or compound part.
// o: { id, describedBy, raw, standalone, labels, tag, name? }
function buildControl(field, o) {
  const kind = field.control ? field.control.kind : 'text';
  const { id, describedBy, raw, tag, labels } = o;
  const name = o.name || field.path;
  const built = {
    control: null, radios: null, group: null, datalist: false, stale: false,
    focusId: id, nodes: [], helpBefore: null
  };

  const radioGroup = (className, items) => {
    const fieldset = make('fieldset', className);
    fieldset.id = id;
    const legend = document.createElement('legend');
    legend.append(...labels, tag);
    fieldset.append(legend);
    const wrap = make('div', 'jzf-radios');
    built.radios = [];
    for (const item of items) {
      const label = make('label', 'jzf-radio-label');
      const radio = document.createElement('input');
      radio.type = 'radio';
      radio.id = id + item.suffix;
      setControlAttributes(radio, field, describedBy, name);
      radio.value = item.value;
      radio.checked = raw === item.value;
      label.append(radio, document.createTextNode(item.text));
      wrap.append(label);
      built.radios.push(radio);
    }
    fieldset.append(wrap);
    built.focusId = built.radios[0].id;
    built.helpBefore = wrap;
    built.group = fieldset;
    built.nodes.push(fieldset);
  };
  const makeLabel = () => {
    const label = make('label', 'jzf-field-label');
    label.htmlFor = id;
    label.append(...labels, tag);
    return label;
  };

  if (kind === 'yes_no') {
    radioGroup('jzf-yesno', [
      { value: 'true', text: t('yes'), suffix: '-yes' },
      { value: 'false', text: t('no'), suffix: '-no' }
    ]);
    return built;
  }
  if (kind === 'checkbox') {
    const values = field.control.values || [];
    const row = make('div', 'jzf-checkbox');
    const box = document.createElement('input');
    box.type = 'checkbox';
    box.id = id;
    setControlAttributes(box, field, describedBy, name);
    box.required = false;
    box.value = values.length ? String(values[0]) : 'true';
    box.checked = raw === 'true';
    const label = makeLabel();
    label.classList.add('jzf-checkbox-label');
    row.append(box, label);
    built.control = box;
    built.helpBefore = row;
    built.nodes.push(row);
    return built;
  }
  if (kind === 'select') {
    const values = field.control.values || [];
    const presentation = selectPresentation(field, o.standalone);
    if (presentation === 'radios') {
      radioGroup('jzf-choice', values.map((value, index) => ({
        value: String(value), text: String(value), suffix: '-o' + (index + 1)
      })));
      built.stale = raw !== '' && !built.radios.some(radio => radio.checked);
      return built;
    }
    let control;
    if (presentation === 'datalist') {
      control = document.createElement('input');
      control.type = 'text';
      control.setAttribute('list', id + '-list');
      const list = document.createElement('datalist');
      list.id = id + '-list';
      for (const value of values) {
        const option = document.createElement('option');
        option.value = String(value);
        list.append(option);
      }
      control.id = id;
      setControlAttributes(control, field, describedBy, name);
      applyInputHints(control, field, 'select');
      const canonical = raw === '' ? null : canonicalOption(field, raw);
      control.value = canonical === null ? raw : canonical;
      built.datalist = true;
      built.nodes.push(makeLabel(), control, list);
    } else {
      control = document.createElement('select');
      const blank = document.createElement('option');
      blank.value = '';
      blank.textContent = t('choose');
      control.append(blank);
      for (const option of values) {
        const item = document.createElement('option');
        item.value = String(option);
        item.textContent = String(option);
        control.append(item);
      }
      control.id = id;
      setControlAttributes(control, field, describedBy, name);
      applyInputHints(control, field, 'select');
      const optionExists = Array.from(control.options).some(option => option.value === raw);
      control.value = optionExists ? raw : '';
      built.stale = !optionExists && raw !== '';
      built.nodes.push(makeLabel(), control);
    }
    built.control = control;
    built.helpBefore = control;
    return built;
  }
  let control;
  if (kind === 'text_area') {
    control = document.createElement('textarea');
  } else {
    control = document.createElement('input');
    if (kind === 'date') {
      control.type = 'date';
    } else {
      control.type = 'text';
      if (kind === 'number') {
        control.setAttribute('inputmode', field.integer ? 'numeric' : 'decimal');
      }
    }
  }
  control.id = id;
  setControlAttributes(control, field, describedBy, name);
  applyInputHints(control, field, kind);
  control.value = raw;
  built.control = control;
  built.helpBefore = control;
  built.nodes.push(makeLabel(), control);
  return built;
}

// One shared unit per compound key within a registry (the page, or one row of a rows field):
// fieldset of parts, shared note/message, shared follow-ups.
function ensureCompoundUI(definition, field, order, registry, makeId) {
  let compound = registry.get(definition.key);
  if (compound) return compound;
  const id = makeId();
  const legendText = definition.legend || displayOf(field);
  const unit = make('div', 'jzf-unit jzf-compound-unit');
  unit.dataset.compound = definition.key;
  const fieldset = make('fieldset', 'jzf-compound');
  const legend = document.createElement('legend');
  const tag = make('span', 'jzf-tag jzf-tag-optional', t('optional'));
  legend.append(make('span', '', legendText), tag);
  const parts = make('div', 'jzf-parts');
  fieldset.append(legend, parts);
  const note = make('div', 'jzf-note');
  note.hidden = true;
  const msg = make('div', 'jzf-message');
  msg.id = id + '-message';
  msg.dataset.msg = field.path;
  const followups = make('div', 'jzf-followups');
  followups.dataset.followups = '';
  followups.hidden = true;
  unit.append(fieldset, note, msg, followups);
  compound = {
    key: definition.key, legend: legendText, unit, fieldset, parts, tag, note, msg, followups,
    messageId: id + '-message', subgroups: new Map(), members: [], order
  };
  registry.set(definition.key, compound);
  return compound;
}

// Option group: boolean fields asked as one question. One unit per compound key:
// fieldset of options (tick boxes, or radios when exclusive), shared note/message/follow-ups.
function ensureChoiceUI(definition, field, order, registry, makeId) {
  let choice = registry.get(definition.key);
  if (choice) return choice;
  const id = makeId();
  const exclusive = Boolean(definition.exclusive);
  const required = Boolean(definition.required);
  const legendText = definition.legend || displayOf(field);
  const groupKey = field.group || '';
  const sameAsGroup = groupTitle(groupsByKey.get(groupKey), groupKey).trim().toLowerCase()
    === legendText.trim().toLowerCase();
  const hintText = t(exclusive ? 'choose_one' : 'choose_all');
  const unit = make('div', 'jzf-unit jzf-compound-unit');
  unit.dataset.compound = definition.key;
  const fieldset = make('fieldset', 'jzf-compound jzf-options-group');
  fieldset.dataset.exclusive = exclusive ? 'true' : 'false';
  const legend = document.createElement('legend');
  const tag = make('span', 'jzf-tag ' + (required ? 'jzf-tag-required' : 'jzf-tag-optional'),
    required ? t('required') : t('optional'));
  legend.append(make('span', '', sameAsGroup ? hintText : legendText), tag);
  fieldset.append(legend);
  if (!sameAsGroup) {
    const hint = make('small', 'jzf-help jzf-options-hint', hintText);
    hint.id = id + '-hint';
    fieldset.setAttribute('aria-describedby', hint.id);
    fieldset.append(hint);
  }
  const options = make('div', 'jzf-options');
  fieldset.append(options);
  let clear = null;
  if (exclusive && !required) {
    clear = make('button', 'jzf-choice-clear', t('clear_choice'));
    clear.type = 'button';
    clear.hidden = true;
    fieldset.append(clear);
  }
  const note = make('div', 'jzf-note');
  note.hidden = true;
  const msg = make('div', 'jzf-message');
  msg.id = id + '-message';
  msg.dataset.msg = field.path;
  const followups = make('div', 'jzf-followups');
  followups.dataset.followups = '';
  followups.hidden = true;
  unit.append(fieldset, note, msg, followups);
  choice = {
    key: definition.key, legend: legendText, unit, fieldset, options, tag, note, msg, followups,
    messageId: id + '-message', subgroups: new Map(), members: [], order,
    choice: true, exclusive, required, clear
  };
  if (clear) clear.addEventListener('click', () => clearChoice(choice));
  registry.set(definition.key, choice);
  return choice;
}

// One option of a group. The answer stays per path: checked -> 'true', unchecked -> blank.
function buildChoiceMember(field, ctx) {
  const definition = field.compound;
  const fieldId = ctx.id;
  const helpId = fieldId + '-help';
  const noteId = fieldId + '-note';
  const describedBy = helpId + ' ' + noteId;
  const choice = ensureChoiceUI(definition, field, ctx.order, ctx.compounds, ctx.compoundId);
  const partText = definition.part || displayOf(field);
  const row = make('div', 'jzf-option jzf-check');
  row.dataset.path = field.path;
  const input = document.createElement('input');
  input.type = choice.exclusive ? 'radio' : 'checkbox';
  input.id = fieldId;
  input.name = choice.exclusive ? choice.key : field.path;
  input.value = choice.exclusive ? field.path : 'true';
  input.checked = ctx.raw === 'true';
  input.setAttribute('aria-describedby', describedBy);
  input.setAttribute('aria-invalid', 'false');
  const label = make('label', 'jzf-option-label', partText);
  label.htmlFor = fieldId;
  const help = make('small', 'jzf-help');
  help.id = helpId;
  help.textContent = field.help || '';
  help.hidden = !field.help;
  row.append(input, label, help);
  choice.options.append(row);
  const note = make('span', 'jzf-note-item');
  note.id = noteId;
  note.hidden = true;
  choice.note.append(note);
  const ui = {
    field, unit: choice.unit, row, followups: choice.followups, controlWrap: row, control: input,
    radios: null, yesNoFieldset: null, focusId: fieldId, tag: make('span', 'jzf-tag'), help, note,
    msg: choice.msg, displayText: partText, parentPath: null, describedBy, messageId: choice.messageId,
    containerGroup: field.group || '', subgroups: choice.subgroups, compound: choice,
    partLabel: partText, datalist: false, error: '', skipOffer: false, rows: null,
    interacted: false, announceName: choice.legend, choice: true
  };
  choice.members.push(ui);
  return ui;
}

// Radios of one group fire change only on the newly checked one: re-read every other member.
// Returns the paths whose draft changed.
function refreshChoiceDrafts(choice, exceptPath) {
  const changed = [];
  for (const member of choice.members) {
    const path = member.field.path;
    if (path === exceptPath) continue;
    const raw = readDomRaw(member.field);
    if (draftValues.get(path) === raw) continue;
    draftValues.set(path, raw);
    editedSinceModel.add(path);
    interacted.add(path);
    changed.push(path);
  }
  return changed;
}

function clearChoice(choice) {
  for (const member of choice.members) member.control.checked = false;
  revision++;
  hasUnsentChanges = true;
  const changed = [];
  for (const member of choice.members) {
    const path = member.field.path;
    draftValues.set(path, '');
    editedSinceModel.add(path);
    interacted.add(path);
    changed.push(path);
  }
  applyRules(false);
  if (onFieldChangedHook) for (const path of changed) onFieldChangedHook(path);
  const first = choice.members.find(member => !member.row.hidden) || choice.members[0];
  if (first) first.control.focus();
}

// Returns true when the typed text was replaced by the matching listed option.
function normalizeDatalist(ui) {
  const control = ui.control;
  if (!control || control.value === '') return false;
  const canonical = canonicalOption(ui.field, control.value);
  if (canonical !== null && canonical !== control.value) {
    control.value = canonical;
    return true;
  }
  return false;
}

// Builds the DOM of one answer slot: a page field, or a rows column (ctx.cell).
// ctx: { id, raw, compounds, compoundId(), order, cell, onStale? }. Registers nothing.
function buildFieldCell(field, ctx) {
  const kind = field.control ? field.control.kind : 'text';
  if (field.compound && field.compound.kind === 'choice' && kind === 'yes_no' && !ctx.cell) {
    return buildChoiceMember(field, ctx);
  }
  const fieldId = ctx.id;
  const helpId = fieldId + '-help';
  const noteId = fieldId + '-note';
  const messageId = fieldId + '-message';
  const describedBy = helpId + ' ' + noteId;
  const definition = field.compound && field.compound.key && kind !== 'checkbox' ? field.compound : null;
  const compound = definition
    ? ensureCompoundUI(definition, field, ctx.order, ctx.compounds, ctx.compoundId) : null;
  const displayText = displayOf(field);
  const partLabel = compound ? (definition.part || displayText) : '';
  const row = make('div', compound ? 'jzf-part' : 'jzf-field');
  // A row cell is its own unit; a page field sits in a unit with its follow-ups.
  const unit = compound ? compound.unit : (ctx.cell ? row : make('div', 'jzf-unit'));
  if (!compound && !ctx.cell) unit.dataset.path = field.path;
  if (compound) {
    row.dataset.path = field.path;
    if (NARROW_PART.test(partLabel)) row.dataset.width = 'narrow';
  }
  // A compound part is its own wrapper; a standalone field wraps label + control.
  const controlWrap = compound ? row : make('div', 'jzf-control-wrap');
  const tag = make('span', 'jzf-tag ' + (field.required ? 'jzf-tag-required' : 'jzf-tag-optional'));
  tag.textContent = field.required ? t('required') : t('optional');
  const built = buildControl(field, {
    id: fieldId,
    describedBy,
    raw: ctx.raw,
    standalone: !compound && !ctx.cell,
    name: field.path,
    labels: compound ? [make('span', '', partLabel)] : labelNodes(field, displayText),
    tag
  });
  const { control, radios } = built;
  if (built.stale && ctx.onStale) ctx.onStale();
  controlWrap.append(...built.nodes);

  const help = make('small', 'jzf-help');
  help.id = helpId;
  help.textContent = field.help || '';
  help.hidden = !field.help;
  // Hints sit above the control so autofill/picker popovers never cover them.
  built.helpBefore.parentNode.insertBefore(help, built.helpBefore);

  let note;
  let message;
  let followups;
  if (compound) {
    note = make('span', 'jzf-note-item');
    note.id = noteId;
    note.hidden = true;
    compound.note.append(note);
    message = compound.msg;
    followups = compound.followups;
    compound.parts.append(row);
  } else {
    note = make('div', 'jzf-note');
    note.id = noteId;
    note.hidden = true;
    message = make('div', 'jzf-message');
    message.id = messageId;
    message.dataset.msg = field.path;
    row.append(controlWrap, note, message);
    followups = make('div', 'jzf-followups');
    followups.dataset.followups = '';
    followups.hidden = true;
    if (!ctx.cell) unit.append(row, followups);
  }

  const ui = {
    field, unit, row, followups, controlWrap, control, radios, yesNoFieldset: built.group,
    focusId: built.focusId, tag, help, note, msg: message, displayText, parentPath: null,
    describedBy, messageId: compound ? compound.messageId : messageId,
    containerGroup: field.group || '', subgroups: compound ? compound.subgroups : new Map(),
    compound, partLabel, datalist: built.datalist, error: '', skipOffer: false, rows: null,
    interacted: false,
    announceName: compound ? compound.legend + ', ' + partLabel : displayText
  };
  if (compound) compound.members.push(ui);
  return ui;
}

function bindCell(ui, handlers) {
  if (ui.radios) {
    for (const radio of ui.radios) {
      radio.addEventListener('change', handlers.edit);
      radio.addEventListener('blur', handlers.blur);
    }
  } else if (ui.control) {
    ui.control.addEventListener('input', handlers.edit);
    ui.control.addEventListener('change', handlers.edit);
    ui.control.addEventListener('blur', handlers.blur);
  }
}

function createFieldUI(field, index) {
  const kind = field.control ? field.control.kind : 'text';
  if (kind === 'rows') return createRowsUI(field, index);
  const ui = buildFieldCell(field, {
    id: 'jzf-f-' + (index + 1),
    raw: normalizedRaw(field),
    compounds: compoundUIByKey,
    compoundId: () => 'jzf-c-' + (compoundUIByKey.size + 1),
    order: index,
    cell: false,
    onStale: () => draftValues.set(field.path, '')
  });
  fieldUI.set(field.path, ui);

  bindCell(ui, {
    edit: event => {
      if (ui.datalist && event && event.type === 'change') normalizeDatalist(ui);
      revision++;
      hasUnsentChanges = true;
      editedSinceModel.add(field.path);
      interacted.add(field.path);
      const currentRaw = readDomRaw(field);
      draftValues.set(field.path, currentRaw);
      const siblings = ui.choice ? refreshChoiceDrafts(ui.compound, field.path) : [];
      if (currentRaw !== '' && skippedSet.has(field.path)) {
        skippedSet.delete(field.path);
        setControlDisabled(ui, false);
      }
      applyRules(true);
      if (ui.error) validateField(field);
      if (onFieldChangedHook) {
        onFieldChangedHook(field.path);
        for (const path of siblings) onFieldChangedHook(path);
      }
    },
    blur: event => {
      // Moving between the options of one group is not leaving the question.
      if (ui.choice && event && event.relatedTarget && ui.compound.fieldset.contains(event.relatedTarget)) return;
      if (ui.datalist && normalizeDatalist(ui)) draftValues.set(field.path, readDomRaw(field));
      if (!interacted.has(field.path) && !ui.error) return;
      const hadError = Boolean(ui.error);
      const error = validateField(field);
      if (error && !hadError) announce(ui.announceName + ': ' + error);
    }
  });
  return ui;
}

function activeFocusPath() {
  const active = document.activeElement;
  if (!active) return null;
  for (const [path, ui] of fieldUI.entries()) {
    if (ui.control === active || (ui.radios && ui.radios.includes(active))) return path;
  }
  return null;
}

function renderHeaderAndFooter() {
  const product = model.product || '';
  titleEl.textContent = t('title') + (product ? ' — ' + product : '');
  const formName = model.form_name || '';
  introEl.textContent = formName ? t('intro', { form: formName }) : t('intro_generic');
  if (model.skip_target) {
    introEl.textContent += ' ' + t('intro_skip', { target: model.skip_target });
  }
  sendButton.textContent = busy ? t('sending') : sendLabel();
  if (expiresEl) {
    if (typeof window.__jzfFormatExpires === 'function' && model.expires_at) {
      expiresEl.textContent = window.__jzfFormatExpires(model.expires_at);
      expiresEl.hidden = !expiresEl.textContent;
    } else {
      expiresEl.hidden = true;
    }
  }
  manualEl.replaceChildren();
  const manual = Array.isArray(model.manual) ? model.manual : [];
  if (manual.length) {
    const heading = document.createElement('h2');
    heading.textContent = t('manual', { target: model.skip_target || '' });
    const list = document.createElement('ul');
    for (const item of manual) {
      const entry = document.createElement('li');
      entry.textContent = item.label || item.path || '';
      list.append(entry);
    }
    manualEl.append(heading, list);
    manualEl.hidden = false;
  } else {
    manualEl.hidden = true;
  }
}

function render(newModel, options) {
  const preserveDraft = Boolean(options && options.preserveDraft);
  const preserveFocusPath = options && options.preserveFocus ? activeFocusPath() : null;
  const hadRenderedForm = fieldUI.size > 0;
  const previouslyVisible = new Map();
  const previousPaths = new Set(fieldUI.keys());
  for (const [path, ui] of fieldUI.entries()) previouslyVisible.set(path, !ui.row.hidden);

  if (preserveDraft) {
    for (const field of (model.fields || [])) {
      const state = fieldState.get(field.path);
      if (state && state.visible && !(state.skippable && skippedSet.has(field.path))) {
        draftValues.set(field.path, draftFor(field));
      }
    }
  }

  model = newModel;
  editedSinceModel.clear();
  const fields = Array.isArray(model.fields) ? model.fields : [];
  if (!preserveDraft) {
    const nextDraft = new Map();
    for (const field of fields) {
      nextDraft.set(field.path, draftValues.has(field.path) ? draftValues.get(field.path) : valueToRaw(field.current));
    }
    draftValues = nextDraft;
    if (Array.isArray(model.skipped)) {
      for (const path of model.skipped) if (typeof path === 'string') skippedSet.add(path);
    }
  } else {
    const validPaths = new Set(fields.map(field => field.path));
    for (const field of fields) {
      if (!draftValues.has(field.path)) draftValues.set(field.path, valueToRaw(field.current));
    }
    for (const path of Array.from(skippedSet)) if (!validPaths.has(path)) skippedSet.delete(path);
  }

  renderHeaderAndFooter();
  const nextForm = document.createElement('form');
  nextForm.id = 'jzf-form';
  nextForm.noValidate = true;
  fieldUI = new Map();
  groupUI = [];
  groupUIByKey = new Map();
  groupsByKey = new Map();
  renderedContextKeys = new Set();
  fieldOrder = new Map(fields.map((field, index) => [field.path, index]));
  renderForm = nextForm;
  compoundUIByKey = new Map();
  answeredPlaced = new Set();
  answeredByGroup = new Map();
  for (const entry of (Array.isArray(model.answered) ? model.answered : [])) {
    if (!entry || typeof entry !== 'object') continue;
    const key = entry.group || '';
    if (!answeredByGroup.has(key)) answeredByGroup.set(key, []);
    answeredByGroup.get(key).push(entry);
  }
  const groups = Array.isArray(model.groups) ? model.groups.slice() : [];
  for (const group of groups) {
    if (!groupsByKey.has(group.key || '')) groupsByKey.set(group.key || '', group);
  }
  for (const field of fields) {
    const key = field.group || '';
    if (!groupsByKey.has(key)) {
      const fallback = { key, name: key, row: null, context: [] };
      groups.push(fallback);
      groupsByKey.set(key, fallback);
    }
  }

  fields.forEach((field, index) => createFieldUI(field, index));
  const fieldMap = new Map(fields.map(field => [field.path, field]));
  const roots = fields.filter(field => !field.parent || !fieldMap.has(field.parent));
  const rootGroupOrder = [];
  for (const group of groups) {
    const key = group.key || '';
    if (roots.some(field => (field.group || '') === key) && !rootGroupOrder.includes(key)) rootGroupOrder.push(key);
  }
  for (const field of roots) {
    const key = field.group || '';
    if (!rootGroupOrder.includes(key)) rootGroupOrder.push(key);
  }
  for (const key of rootGroupOrder) ensureTopGroup(key, nextForm);
  for (const field of roots) placeUnit(field.path, null);
  for (const field of fields) {
    if (field.parent && fieldMap.has(field.parent)) placeUnit(field.path, field.parent);
  }
  for (const field of fields) {
    const ui = fieldUI.get(field.path);
    if (!nextForm.contains(ui.unit)) placeUnit(field.path, null);
  }
  renderAnsweredOnly(nextForm, groups);
  stepsRender(nextForm);

  const previousForm = formEl();
  if (previousForm) previousForm.replaceWith(nextForm);
  applyRules(hadRenderedForm, previouslyVisible, previousPaths);
  if (preserveFocusPath) {
    const targetUI = fieldUI.get(preserveFocusPath);
    if (targetUI) {
      const target = document.getElementById(targetUI.focusId);
      if (target && !target.disabled) target.focus();
    }
  }
}

function setControlDisabled(ui, disabled) {
  if (ui.rows) {
    setRowsDisabled(ui, disabled);
    return;
  }
  if (ui.radios) {
    for (const radio of ui.radios) {
      radio.disabled = disabled;
      if (disabled) radio.checked = false;
    }
  } else if (ui.control) {
    ui.control.disabled = disabled;
    if (disabled) {
      if (ui.control.type === 'checkbox' || ui.control.type === 'radio') ui.control.checked = false;
      else ui.control.value = '';
    }
  }
}

// Groups whose every question is already answered collapse into one final card.
function renderAnsweredOnly(form, groups) {
  const keys = Array.from(answeredByGroup.keys()).filter(key => !answeredPlaced.has(key));
  if (!keys.length) return;
  const position = key => {
    const index = groups.findIndex(group => (group.key || '') === key);
    return index < 0 ? Number.MAX_SAFE_INTEGER : index;
  };
  keys.sort((left, right) => position(left) - position(right));
  const fieldset = document.createElement('fieldset');
  fieldset.className = 'jzf-group jzf-answered-only';
  const legend = document.createElement('legend');
  let total = 0;
  for (const key of keys) total += answeredByGroup.get(key).length;
  legend.textContent = t('already', { n: total });
  fieldset.append(legend);
  for (const key of keys) {
    const entries = answeredByGroup.get(key);
    fieldset.append(answeredDetails(groupTitle(groupsByKey.get(key), key) + ' (' + entries.length + ')', entries));
  }
  form.append(fieldset);
  groupUI.push({ fieldset, hasContext: true, topLevel: true });
}

// Notes of compound parts share one container under the parts, prefixed by the part label.
function syncNote(ui) {
  if (ui.compound) ui.compound.note.hidden = ui.compound.members.every(member => member.note.hidden);
}

function showNote(ui, text) {
  ui.note.textContent = ui.compound ? ui.partLabel + ': ' + text : text;
  ui.note.hidden = false;
  syncNote(ui);
}

function hideNote(ui) {
  ui.note.replaceChildren();
  ui.note.hidden = true;
  syncNote(ui);
}

function setSkippedNote(ui) {
  const text = t('skipped_note', { target: model.skip_target || '' });
  ui.note.replaceChildren(document.createTextNode(ui.compound ? ui.partLabel + ': ' + text : text));
  const undo = document.createElement('button');
  undo.type = 'button';
  undo.className = 'jzf-undo';
  undo.textContent = t('undo');
  undo.addEventListener('click', () => undoSkip(ui.field.path));
  ui.note.append(document.createTextNode(' '), undo);
  ui.note.hidden = false;
  syncNote(ui);
}

function skipField(path) {
  const ui = fieldUI.get(path);
  const state = fieldState.get(path);
  if (!ui || !state || !state.skippable || !model.skip_target) return;
  const kind = ui.field.control ? ui.field.control.kind : 'text';
  if (!isBlankRaw(readDomRaw(ui.field), kind)) return;
  skippedSet.add(path);
  draftValues.set(path, '');
  setControlDisabled(ui, true);
  clearFieldError(ui);
  setSkippedNote(ui);
  revision++;
  hasUnsentChanges = true;
  applyRules(false);
  if (onFieldChangedHook) onFieldChangedHook(path);
}

function undoSkip(path) {
  const ui = fieldUI.get(path);
  if (!ui) return;
  skippedSet.delete(path);
  setControlDisabled(ui, false);
  draftValues.set(path, '');
  hideNote(ui);
  revision++;
  hasUnsentChanges = true;
  applyRules(false);
  if (onFieldChangedHook) onFieldChangedHook(path);
  const target = document.getElementById(ui.focusId);
  if (target) target.focus();
}

function setDescribedError(ui, shown) {
  const value = shown ? ui.describedBy + ' ' + ui.messageId : ui.describedBy;
  const targets = ui.rows ? [ui.row] : (ui.radios || (ui.control ? [ui.control] : []));
  for (const element of targets) {
    element.setAttribute('aria-describedby', value);
    // aria-invalid is not defined for the group that holds a rows field.
    if (!ui.rows) element.setAttribute('aria-invalid', shown ? 'true' : 'false');
  }
}

// The message area belongs to the field, or to the whole compound (first failing part wins).
function paintMessage(ui) {
  const owner = ui.compound ? ui.compound.members.find(member => member.error) : ui;
  ui.msg.replaceChildren();
  if (!owner || !owner.error) return;
  ui.msg.append(document.createTextNode(ui.compound && !ui.compound.choice ? owner.partLabel + ': ' + owner.error : owner.error));
  if (model.skip_target && owner.skipOffer) {
    ui.msg.append(document.createTextNode(' '));
    const skip = document.createElement('button');
    skip.type = 'button';
    skip.className = 'jzf-skip-offer';
    skip.textContent = t('skip', { target: model.skip_target });
    // One skip covers every failing part of a compound: a telephone number is left as a whole.
    const targets = ui.compound ? ui.compound.members.filter(member => member.skipOffer) : [owner];
    skip.addEventListener('click', () => targets.forEach(member => skipField(member.field.path)));
    ui.msg.append(skip);
  }
}

function clearFieldError(ui) {
  ui.error = '';
  ui.skipOffer = false;
  paintMessage(ui);
  setDescribedError(ui, false);
}

function setFieldError(ui, message, skipOffer) {
  ui.error = message;
  ui.skipOffer = Boolean(skipOffer)
    || (Boolean(model.skip_target) && message === t('err_required_skippable', { target: model.skip_target }));
  paintMessage(ui);
  setDescribedError(ui, true);
}

// A required option group needs one checked option; the error is shared by every visible option.
function validateChoice(choice) {
  const visible = choice.members.filter(member => {
    const state = fieldState.get(member.field.path);
    return Boolean(state && state.visible);
  });
  const error = visible.length && choice.required && !visible.some(member => member.control.checked)
    ? t('err_required') : '';
  for (const member of visible) {
    if (error) setFieldError(member, error);
    else clearFieldError(member);
  }
  return error;
}

function validateField(field) {
  const state = fieldState.get(field.path);
  const ui = fieldUI.get(field.path);
  if (!state || !ui || !state.visible) return '';
  if (state.skippable && skippedSet.has(field.path)) {
    clearFieldError(ui);
    return '';
  }
  if (ui.choice) return validateChoice(ui.compound);
  if (ui.rows) return validateRowsField(field, ui, state);
  const kind = field.control ? field.control.kind : 'text';
  const raw = readDomRaw(field);
  let error = '';
  if (isBlankRaw(raw, kind)) {
    // A checkbox is never a missing answer: unchecked means no.
    if (state.required && kind !== 'checkbox') error = state.skippable ? t('err_required_skippable', { target: model.skip_target }) : t('err_required');
  } else if (field.reason === 'invalid' && !editedSinceModel.has(field.path) && raw === valueToRaw(field.current)) {
    error = t('err_invalid');
  } else if (kind === 'number') {
    const trimmed = String(raw).trim();
    const validPattern = field.integer ? /^-?\d+$/ : /^-?\d+(\.\d+)?$/;
    if (!validPattern.test(trimmed) || !Number.isFinite(Number(trimmed))) {
      error = t('err_invalid');
    }
  } else if (ui.datalist && canonicalOption(field, raw) === null) {
    error = t('choose_listed');
  }
  if (!error && ui.control && typeof ui.control.checkValidity === 'function' && !ui.control.checkValidity()) {
    error = t('err_invalid');
  }
  if (error) setFieldError(ui, error);
  else clearFieldError(ui);
  return error;
}

function updateProgress() {
  let total = 0;
  let done = 0;
  for (const field of (model.fields || [])) {
    const state = fieldState.get(field.path);
    if (!state || !state.visible || !state.required) continue;
    const kind = field.control ? field.control.kind : 'text';
    if (kind === 'checkbox') continue;
    total++;
    if (state.skippable && skippedSet.has(field.path)) done++;
    else if (!isBlankRaw(readDomRaw(field), kind)) done++;
  }
  for (const compound of compoundUIByKey.values()) {
    if (!compound.choice || !compound.required) continue;
    const visible = compound.members.filter(member => {
      const state = fieldState.get(member.field.path);
      return Boolean(state && state.visible);
    });
    if (!visible.length) continue;
    total++;
    if (visible.some(member => member.control.checked)) done++;
  }
  progressEl.textContent = total ? t('progress', { done, total }) : '';
}

function placeReanchoredFields() {
  const fields = Array.isArray(model.fields) ? model.fields : [];
  const rules = Array.isArray(model.rules) ? model.rules : [];
  const fieldMap = new Map(fields.map(field => [field.path, field]));
  const visibleMap = new Map(fields.map(field => [field.path, Boolean(fieldState.get(field.path)?.visible)]));
  const position = new Map(fields.map((field, index) => [field.path, index]));
  for (const field of fields) {
    const ui = fieldUI.get(field.path);
    if (!ui || ui.compound) continue;
    const triggers = Array.from(new Set(rules
      .filter(rule => rule.field === field.path && (rule.effect === 'required' || rule.effect === 'shown')
        && fieldMap.has(rule.when_field))
      .map(rule => rule.when_field)))
      .sort((left, right) => position.get(left) - position.get(right));
    if (triggers.length < 2) continue;
    const safeTriggers = triggers.filter(trigger => {
      const triggerUI = fieldUI.get(trigger);
      return triggerUI && !ui.unit.contains(triggerUI.unit);
    });
    const triggerHolds = trigger => rules.some(rule =>
      rule.field === field.path && (rule.effect === 'required' || rule.effect === 'shown')
      && rule.when_field === trigger
      && ruleHolds(rule, fieldMap, visibleMap));
    const currentAnchor = ui.parentPath;
    if (currentAnchor && triggerHolds(currentAnchor) && visibleMap.get(currentAnchor)) continue;
    const nextAnchor = safeTriggers.find(trigger => triggerHolds(trigger) && visibleMap.get(trigger))
      || (field.parent && fieldMap.has(field.parent) ? field.parent : null);
    if (nextAnchor === currentAnchor || ui.unit.contains(document.activeElement)) continue;
    placeUnit(field.path, nextAnchor);
  }
}

function containsVisibleField(container) {
  return Array.from(container.querySelectorAll('.jzf-field, .jzf-part, .jzf-option, fieldset.jzf-rows'))
    .some(field => !field.hidden && !field.closest('fieldset.jzf-rows[hidden]'));
}

function refreshContainerVisibility() {
  for (const ui of fieldUI.values()) {
    ui.followups.hidden = !containsVisibleField(ui.followups);
    for (const subgroup of ui.subgroups.values()) {
      subgroup.hidden = !containsVisibleField(subgroup);
    }
  }
  for (const compound of compoundUIByKey.values()) {
    if (compound.choice) compound.unit.hidden = compound.fieldset.hidden && compound.followups.hidden;
  }
  for (const group of groupUI) {
    group.fieldset.hidden = !containsVisibleField(group.fieldset)
      && !(group.topLevel && group.hasContext);
  }
}

function setLeftOut(ui, on) {
  if (ui.compound) {
    ui.row.classList.toggle('jzf-leftout', on);
  } else if (ui.rows) {
    ui.rows.list.hidden = on;
    ui.rows.add.hidden = on;
  } else {
    ui.controlWrap.hidden = on;
  }
}

// An option group is Required by its own flag; it hides with its last visible option and
// offers "Clear selection" only for an optional exclusive group with something selected.
function updateChoice(choice, memberState) {
  let anyVisible = false;
  let anyChecked = false;
  for (const member of choice.members) {
    const state = memberState(member);
    if (!state || !state.visible) continue;
    anyVisible = true;
    if (member.control.checked) anyChecked = true;
  }
  choice.tag.textContent = choice.required ? t('required') : t('optional');
  choice.tag.className = 'jzf-tag ' + (choice.required ? 'jzf-tag-required' : 'jzf-tag-optional');
  choice.fieldset.hidden = !anyVisible;
  if (choice.clear) choice.clear.hidden = !anyChecked;
  syncNote(choice.members[0]);
}

// A compound's legend is Required when any visible part is; its fieldset hides with its last part.
// memberState(member) -> { visible, required } | undefined
function updateCompound(compound, memberState) {
  if (compound.choice) {
    updateChoice(compound, memberState);
    return;
  }
  let anyVisible = false;
  let anyRequired = false;
  for (const member of compound.members) {
    const state = memberState(member);
    if (!state || !state.visible) continue;
    anyVisible = true;
    if (state.required) anyRequired = true;
  }
  for (const member of compound.members) {
    const state = memberState(member);
    member.tag.hidden = !(state && state.visible && anyRequired && !state.required);
  }
  compound.tag.textContent = anyRequired ? t('required') : t('optional');
  compound.tag.className = 'jzf-tag ' + (anyRequired ? 'jzf-tag-required' : 'jzf-tag-optional');
  compound.fieldset.hidden = !anyVisible;
  syncNote(compound.members[0]);
}

function refreshCompounds() {
  for (const compound of compoundUIByKey.values()) {
    updateCompound(compound, member => fieldState.get(member.field.path));
  }
}

function applyRules(animateNew, previouslyVisible, previousPaths) {
  const previous = previouslyVisible || new Map(Array.from(fieldUI, ([path, ui]) => [path, !ui.row.hidden]));
  const oldPaths = previousPaths || new Set(fieldUI.keys());
  computeFixpoint();
  placeReanchoredFields();
  let revealed = 0;
  for (const field of (model.fields || [])) {
    const ui = fieldUI.get(field.path);
    const state = fieldState.get(field.path);
    if (!ui || !state) continue;
    // Rows fields are laid out and validated by rows.js; everything else is generic.
    const kind = field.control ? field.control.kind : 'text';
    const wasVisible = Boolean(previous.get(field.path));
    const isNew = oldPaths.has(field.path) === false;
    if (state.forbiddenLeftOut) {
      ui.row.hidden = false;
      setLeftOut(ui, true);
      ui.help.hidden = true;
      showNote(ui, t('left_out', { reason: state.leftOutReason }));
      clearFieldError(ui);
      continue;
    }
    if (!state.visible) {
      ui.row.hidden = true;
      hideNote(ui);
      clearFieldError(ui);
      continue;
    }

    ui.row.hidden = false;
    setLeftOut(ui, false);
    ui.help.hidden = !field.help;
    if (animateNew && ((wasVisible === false && oldPaths.has(field.path)) || (isNew && oldPaths.size > 0))) {
      ui.row.classList.remove('jzf-reveal');
      void ui.row.offsetWidth;
      ui.row.classList.add('jzf-reveal');
      revealed++;
    }
    const required = state.required && kind !== 'checkbox';
    ui.tag.textContent = required ? t('required') : t('optional');
    ui.tag.className = 'jzf-tag ' + (required ? 'jzf-tag-required' : 'jzf-tag-optional');
    if (ui.radios) {
      for (const radio of ui.radios) radio.required = required;
    } else if (ui.control) {
      ui.control.required = required;
    }

    if (state.skippable && skippedSet.has(field.path)) {
      setControlDisabled(ui, true);
      clearFieldError(ui);
      setSkippedNote(ui);
    } else {
      if (skippedSet.has(field.path)) skippedSet.delete(field.path);
      setControlDisabled(ui, false);
      if (state.neededReason) showNote(ui, t('needed', { reason: state.neededReason }));
      else hideNote(ui);
    }
    if (field.reason === 'invalid' && !editedSinceModel.has(field.path) && readDomRaw(field) === valueToRaw(field.current)) {
      setFieldError(ui, t('err_invalid'));
    }
  }
  refreshCompounds();
  refreshContainerVisibility();
  stepsRefresh();
  updateProgress();
  if (revealed && liveEl) {
    liveEl.textContent = t(revealed === 1 ? 'followup_one' : 'followup', { n: revealed });
  }
}

function setErrorForPath(path, message) {
  const ui = fieldUI.get(path);
  const state = fieldState.get(path);
  if (!ui || !state || !state.visible) return false;
  setFieldError(ui, message || t('err_invalid'));
  return true;
}

function collectProblems(serverIssues, scope) {
  const blockers = [];
  const skippable = [];
  const globalMessages = [];
  const seen = new Set();
  // A compound is listed once, under its legend, at its first failing part.
  const compoundItems = new Map();
  const itemFor = (ui, message) => ({
    path: ui.field.path,
    paths: [ui.field.path],
    label: ui.compound ? ui.compound.legend : ui.displayText,
    message,
    focusId: ui.focusId
  });
  const push = (item, ui, isSkippable) => {
    if (ui.compound) {
      const existing = compoundItems.get(ui.compound.key);
      if (existing) {
        if (existing.bucket === skippable && !isSkippable) {
          skippable.splice(skippable.indexOf(existing.item), 1);
          blockers.push(existing.item);
          existing.bucket = blockers;
        } else if (existing.bucket === skippable) {
          // Bulk skip leaves every blank part of the compound, not only the listed one.
          existing.item.paths.push(item.path);
        }
        return;
      }
      compoundItems.set(ui.compound.key, { item, bucket: isSkippable ? skippable : blockers });
    }
    (isSkippable ? skippable : blockers).push(item);
  };
  for (const field of (model.fields || [])) {
    const state = fieldState.get(field.path);
    const ui = fieldUI.get(field.path);
    if (!state || !ui || !state.visible) continue;
    if (scope && !scope(ui)) continue;
    const error = validateField(field);
    if (ui.rows) for (const problem of ui.rows.problems) blockers.push(problem);
    if (!error) continue;
    seen.add(field.path);
    const kind = field.control ? field.control.kind : 'text';
    const blank = isBlankRaw(readDomRaw(field), kind);
    push(itemFor(ui, error), ui, blank && state.required && state.skippable && !state.requiredByRule);
  }
  if (Array.isArray(serverIssues)) {
    for (const issue of serverIssues) {
      const message = issue && issue.message ? String(issue.message) : '';
      const paths = issue && Array.isArray(issue.paths) ? issue.paths : [];
      let matched = false;
      for (const path of paths) {
        const state = fieldState.get(path);
        const ui = fieldUI.get(path);
        if (!ui || !state || !state.visible) continue;
        matched = true;
        if (ui.compound) {
          push(itemFor(ui, message || t('err_invalid')), ui, false);
        } else if (!seen.has(path)) {
          blockers.push(itemFor(ui, message || t('err_invalid')));
        } else {
          const index = skippable.findIndex(item => item.path === path);
          if (index >= 0) blockers.push(skippable.splice(index, 1)[0]);
        }
        seen.add(path);
        setErrorForPath(path, message || t('err_invalid'));
      }
      if (!matched && message) globalMessages.push(message);
    }
  }
  return { blockers, skippable, globalMessages };
}

function focusProblem(event, focusId) {
  event.preventDefault();
  const target = document.getElementById(focusId);
  if (target) {
    // The target may sit in a step that is not showing.
    stepsReveal(target);
    target.focus();
    target.scrollIntoView({ block: 'center' });
  }
}

function appendProblemLinks(list, items) {
  for (const item of items) {
    const entry = document.createElement('li');
    const link = document.createElement('a');
    link.href = '#' + item.focusId;
    link.textContent = item.label + ': ' + item.message;
    link.addEventListener('click', event => focusProblem(event, item.focusId));
    entry.append(link);
    list.append(entry);
  }
}

function showProblems(problems) {
  const { blockers, skippable, globalMessages } = problems;
  const total = blockers.length + skippable.length + globalMessages.length;
  summaryEl.replaceChildren();
  if (!total) {
    summaryEl.hidden = true;
    return;
  }
  const title = document.createElement('p');
  title.className = 'jzf-summary-title';
  if (!blockers.length && !globalMessages.length && skippable.length) {
    title.textContent = skippable.length === 1
      ? t('blank_title_one') : t('blank_title', { n: skippable.length });
  } else {
    title.textContent = total === 1 ? t('summary_one') : t('summary', { n: total });
  }
  summaryEl.append(title);
  const list = document.createElement('ul');
  appendProblemLinks(list, blockers);
  appendProblemLinks(list, skippable);
  if (list.children.length) summaryEl.append(list);
  if (globalMessages.length) {
    const heading = document.createElement('p');
    heading.className = 'jzf-blocked-title';
    heading.textContent = t('blocked');
    summaryEl.append(heading);
  }
  for (const message of globalMessages) {
    const item = document.createElement('p');
    item.className = 'jzf-summary-message';
    item.textContent = message;
    summaryEl.append(item);
  }
  if (!blockers.length && !globalMessages.length && skippable.length) {
    const skipAll = document.createElement('button');
    skipAll.type = 'button';
    skipAll.id = 'jzf-skip-all';
    skipAll.textContent = skippable.length === 1
      ? t('bulk_skip_one', { target: model.skip_target })
      : t('bulk_skip', { n: skippable.length, target: model.skip_target });
    skipAll.addEventListener('click', () => {
      const latest = collectProblems([]);
      if (latest.blockers.length || latest.globalMessages.length) {
        showProblems(latest);
        return;
      }
      for (const path of latest.skippable.flatMap(item => item.paths)) {
        skippedSet.add(path);
        draftValues.set(path, '');
        const ui = fieldUI.get(path);
        if (ui) {
          setControlDisabled(ui, true);
          clearFieldError(ui);
        }
        if (onFieldChangedHook) onFieldChangedHook(path);
      }
      revision++;
      hasUnsentChanges = true;
      applyRules(false);
      summaryEl.replaceChildren();
      summaryEl.hidden = true;
      if (onSkipAll) onSkipAll();
    });
    summaryEl.append(skipAll);
  }
  summaryEl.hidden = false;
  summaryEl.focus();
  summaryEl.scrollIntoView({ block: 'nearest' });
}

function validateAll(serverIssues) {
  const problems = collectProblems(serverIssues);
  if (problems.blockers.length || problems.skippable.length || problems.globalMessages.length) {
    showProblems(problems);
    return false;
  }
  summaryEl.hidden = true;
  return true;
}

function typedFromRaw(field, raw) {
  const kind = field.control ? field.control.kind : 'text';
  if (kind === 'yes_no') return raw === 'true';
  if (kind === 'number') return Number(String(raw).trim());
  if (kind === 'checkbox') return (field.control.values || [])[0];
  if (kind === 'select' && Array.isArray(field.control.values)) {
    const option = canonicalOption(field, raw);
    const text = option === null ? raw : option;
    const match = field.control.values.find(value => String(value) === text);
    if (match !== undefined) return match;
  }
  return raw;
}

function collect() {
  const values = Object.create(null);
  for (const field of (model.fields || [])) {
    const state = fieldState.get(field.path);
    if (!state) continue;
    if (state.forbiddenLeftOut) {
      values[field.path] = '';
      continue;
    }
    if (!state.visible || (state.skippable && skippedSet.has(field.path))) continue;
    const ui = fieldUI.get(field.path);
    if (ui && ui.rows) {
      const rows = rowsCollect(ui);
      if (rows.length) values[field.path] = rows;
      else if (hasCurrentValue(field)) values[field.path] = [];
      continue;
    }
    const raw = readDomRaw(field);
    if (raw === '') {
      if (hasCurrentValue(field)) values[field.path] = '';
      continue;
    }
    values[field.path] = typedFromRaw(field, raw);
  }
  return values;
}

function collectSkipped() {
  const skipped = [];
  for (const field of (model.fields || [])) {
    const state = fieldState.get(field.path);
    if (state && state.visible && state.skippable && skippedSet.has(field.path) && readDomRaw(field) === '') {
      skipped.push(field.path);
    }
  }
  return skipped;
}

root.addEventListener('submit', event => event.preventDefault());

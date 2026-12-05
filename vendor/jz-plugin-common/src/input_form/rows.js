// Repeating rows: a `rows` field is a fieldset of row fieldsets, each holding one answer
// slot per column (columns follow the same rules as page fields, including compounds).
// Cell names are "<path>[<i>].<key>"; the page keeps the row answer in draftValues as an
// array of { column key: raw text } objects, one per row.

function columnField(column, current) {
  return {
    path: '',
    key: column.key,
    display: column.display,
    label: column.label,
    help: column.help || '',
    required: Boolean(column.required),
    control: column.control || { kind: 'text' },
    constraints: column.constraints || {},
    integer: Boolean(column.integer),
    autocomplete: column.autocomplete || '',
    ref: column.ref || '',
    compound: column.compound || null,
    presentation: column.presentation || 'auto',
    when: column.when || null,
    current
  };
}

function cellKind(cell) {
  return cell.field.control ? cell.field.control.kind : 'text';
}

function rowStarted(item) {
  return item.cells.some(cell => cell.shown !== false && !isBlankRaw(readUIRaw(cell), cellKind(cell)));
}

function rowsStarted(ui) {
  return ui.rows.items.some(rowStarted);
}

function rowsToDraft(ui) {
  return ui.rows.items.map(item => {
    const row = {};
    for (const cell of item.cells) row[cell.field.key] = readUIRaw(cell);
    return row;
  });
}

function draftFor(field) {
  const ui = fieldUI.get(field.path);
  return ui && ui.rows ? rowsToDraft(ui) : readDomRaw(field);
}

function rowsSaveDraft(ui) {
  draftValues.set(ui.field.path, rowsToDraft(ui));
}

// Started rows only; blank cells are omitted.
function rowsCollect(ui) {
  const out = [];
  for (const item of ui.rows.items) {
    if (!rowStarted(item)) continue;
    const row = {};
    for (const cell of item.cells) {
      if (cell.shown === false) continue;
      const raw = readUIRaw(cell);
      if (isBlankRaw(raw, cellKind(cell))) continue;
      row[cell.field.key] = typedFromRaw(cell.field, raw);
    }
    out.push(row);
  }
  return out;
}

function renumberRows(ui) {
  const rows = ui.rows;
  rows.items.forEach((item, index) => {
    item.el.dataset.row = String(index);
    item.legend.textContent = t('row_legend', { item: rows.item, n: index + 1 });
    item.remove.textContent = t('remove_row', { item: rows.item, n: index + 1 });
    for (const cell of item.cells) {
      const path = ui.field.path + '[' + index + '].' + cell.field.key;
      cell.field.path = path;
      for (const element of (cell.radios || (cell.control ? [cell.control] : []))) element.name = path;
      if (cell.compound) cell.row.dataset.path = path;
      cell.msg.dataset.msg = path;
    }
  });
}

function syncRows(ui) {
  const rows = ui.rows;
  const count = rows.items.length;
  rows.add.textContent = t(count ? 'add_row' : 'add_first_row', { item: rows.item });
  rows.add.disabled = rows.disabled || count >= rows.max;
  for (const item of rows.items) item.remove.disabled = rows.disabled || count <= rows.min;
}

function setRowsDisabled(ui, disabled) {
  const rows = ui.rows;
  if (rows.disabled === disabled) return;
  rows.disabled = disabled;
  for (const item of rows.items) {
    for (const cell of item.cells) setControlDisabled(cell, disabled);
  }
  syncRows(ui);
}

// Required columns and every per-control check apply only to started rows.
function validateCell(cell, started) {
  if (!started || cell.shown === false) {
    clearFieldError(cell);
    return '';
  }
  const field = cell.field;
  const kind = cellKind(cell);
  const raw = readUIRaw(cell);
  const blank = isBlankRaw(raw, kind);
  let error = '';
  if (blank) {
    if (field.required && kind !== 'checkbox') error = t('err_required');
  } else if (kind === 'number') {
    const trimmed = String(raw).trim();
    const validPattern = field.integer ? /^-?\d+$/ : /^-?\d+(\.\d+)?$/;
    if (!validPattern.test(trimmed) || !Number.isFinite(Number(trimmed))) error = t('err_invalid');
  } else if (cell.datalist && canonicalOption(field, raw) === null) {
    error = t('choose_listed');
  }
  if (!error && !blank && cell.control && typeof cell.control.checkValidity === 'function'
      && !cell.control.checkValidity()) {
    error = t('err_invalid');
  }
  if (error) setFieldError(cell, error);
  else clearFieldError(cell);
  return error;
}

// Validates every cell and records one problem per failing cell (a compound once per row).
// Returns the field-level error: a required rows field with no started row.
function validateRowsField(field, ui, state) {
  const rows = ui.rows;
  rows.problems = [];
  let anyStarted = false;
  rows.items.forEach((item, index) => {
    const started = rowStarted(item);
    if (started) anyStarted = true;
    const listed = new Set();
    for (const cell of item.cells) {
      const message = validateCell(cell, started);
      if (!message) continue;
      if (cell.compound) {
        if (listed.has(cell.compound.key)) continue;
        listed.add(cell.compound.key);
      }
      rows.problems.push({
        path: cell.field.path,
        label: rows.item + ' ' + (index + 1) + ' — ' + (cell.compound ? cell.compound.legend : cell.displayText),
        message,
        focusId: cell.focusId
      });
    }
  });
  if (!anyStarted && state.required) {
    const error = t('rows_required', { item: rows.item });
    setFieldError(ui, error, state.skippable);
    return error;
  }
  clearFieldError(ui);
  return '';
}

function rowsChanged(ui) {
  revision++;
  hasUnsentChanges = true;
  rowsSaveDraft(ui);
  applyRules(false);
  if (onFieldChangedHook) onFieldChangedHook(ui.field.path);
}

function focusRowStart(item) {
  const first = item.cells.find(cell => cell.shown !== false);
  const target = first ? document.getElementById(first.focusId) : null;
  if (target) target.focus();
}

function cellEdit(ui, item, cell, event) {
  if (cell.datalist && event && event.type === 'change') normalizeDatalist(cell);
  cell.interacted = true;
  revision++;
  hasUnsentChanges = true;
  rowsSaveDraft(ui);
  const revealed = applyRowConditions(item);
  // Only cells that already show an error are re-checked; an unstarted row shows none.
  const started = rowStarted(item);
  for (const other of item.cells) {
    if (other.error || !started) validateCell(other, started);
  }
  if (ui.error && rowsStarted(ui)) clearFieldError(ui);
  applyRules(true);
  if (revealed) announce(t(revealed === 1 ? 'followup_one' : 'followup', { n: revealed }));
  if (onFieldChangedHook) onFieldChangedHook(ui.field.path);
}

function cellBlur(ui, item, cell) {
  if (cell.datalist && normalizeDatalist(cell)) rowsSaveDraft(ui);
  if (!cell.interacted && !cell.error) return;
  const hadError = Boolean(cell.error);
  const error = validateCell(cell, rowStarted(item));
  if (error && !hadError) {
    const label = ui.rows.item + ' ' + (ui.rows.items.indexOf(item) + 1) + ', ' + cell.announceName;
    announce(label + ': ' + error);
  }
}

// Value a column condition compares: "true"/"false" for yes/no and checkboxes, the canonical
// option text for lists, the raw text otherwise; null while the cell is blank or not asked.
function whenValue(cell) {
  if (cell.shown === false) return null;
  const kind = cellKind(cell);
  const raw = readUIRaw(cell);
  if (kind === 'checkbox') return raw === 'true' ? 'true' : 'false';
  if (isBlankRaw(raw, kind)) return null;
  if (kind === 'select') {
    const option = canonicalOption(cell.field, raw);
    return option === null ? String(raw) : option;
  }
  return String(raw);
}

// A cell whose column has `when` is asked only while the cell it names holds one of `when.in`;
// `when.required` makes it required while asked. Hidden cells keep their text but count for nothing.
// Returns how many cells were newly shown.
function applyRowConditions(item) {
  const conditional = item.cells.filter(cell => cell.field.when);
  const before = new Map(conditional.map(cell => [cell, cell.shown !== false]));
  for (let pass = 0; pass < item.cells.length; pass++) {
    let changed = false;
    for (const cell of conditional) {
      const when = cell.field.when;
      const source = item.cells.find(other => other !== cell && other.field.key === when.column);
      const value = source ? whenValue(source) : null;
      const shown = value !== null && Array.isArray(when.in)
        && when.in.some(option => String(option) === value);
      if (shown === (cell.shown !== false)) continue;
      cell.shown = shown;
      changed = true;
    }
    if (!changed) break;
  }
  let revealed = 0;
  for (const cell of conditional) {
    const shown = cell.shown !== false;
    if (shown && !before.get(cell)) revealed++;
    cell.row.hidden = !shown;
    if (!shown) clearFieldError(cell);
    cell.field.required = shown && (Boolean(cell.baseRequired) || Boolean(cell.field.when.required));
    const required = cell.field.required && cellKind(cell) !== 'checkbox';
    cell.tag.textContent = required ? t('required') : t('optional');
    cell.tag.className = 'jzf-tag ' + (required ? 'jzf-tag-required' : 'jzf-tag-optional');
    if (cell.radios) {
      for (const radio of cell.radios) radio.required = required;
    } else if (cell.control) {
      cell.control.required = required;
    }
  }
  for (const compound of item.compounds.values()) {
    updateCompound(compound, member => ({
      visible: member.shown !== false,
      required: Boolean(member.field.required)
    }));
  }
  return revealed;
}

// Builds one row (not yet attached) from raw cell strings, or blank.
function buildRowItem(ui, values) {
  const rows = ui.rows;
  const rowId = rows.fieldId + '-r' + (++rows.serial);
  const el = make('fieldset', 'jzf-row');
  const legend = document.createElement('legend');
  el.append(legend);
  const item = { el, legend, cells: [], compounds: new Map(), remove: null };
  rows.columns.forEach((column, columnIndex) => {
    const current = values && values[column.key] !== undefined ? values[column.key] : null;
    const field = columnField(column, current);
    const cell = buildFieldCell(field, {
      id: rowId + '-' + columnIndex,
      raw: normalizeKindRaw(field, valueToRaw(current)),
      compounds: item.compounds,
      compoundId: () => rowId + '-c' + (item.compounds.size + 1),
      order: columnIndex,
      cell: true
    });
    cell.baseRequired = field.required;
    if (!cell.unit.parentNode) el.append(cell.unit);
    item.cells.push(cell);
    bindCell(cell, {
      edit: event => cellEdit(ui, item, cell, event),
      blur: () => cellBlur(ui, item, cell)
    });
  });
  applyRowConditions(item);
  const remove = make('button', 'jzf-row-remove');
  remove.type = 'button';
  remove.addEventListener('click', () => rowsRemove(ui, item));
  item.remove = remove;
  el.append(remove);
  return item;
}

function rowsAdd(ui) {
  const rows = ui.rows;
  if (rows.disabled || rows.items.length >= rows.max) return;
  const item = buildRowItem(ui, null);
  rows.items.push(item);
  rows.list.append(item.el);
  renumberRows(ui);
  syncRows(ui);
  rowsChanged(ui);
  focusRowStart(item);
  announce(t('row_added', { item: rows.item, n: rows.items.length }));
}

function rowsRemove(ui, item) {
  const rows = ui.rows;
  const index = rows.items.indexOf(item);
  if (index < 0 || rows.disabled || rows.items.length <= rows.min) return;
  rows.items.splice(index, 1);
  item.el.remove();
  renumberRows(ui);
  syncRows(ui);
  rowsChanged(ui);
  const next = rows.items[index];
  if (next) focusRowStart(next);
  else rows.add.focus();
  announce(t('row_removed', { item: rows.item }));
}

function createRowsUI(field, index) {
  const control = field.control;
  const fieldId = 'jzf-f-' + (index + 1);
  const helpId = fieldId + '-help';
  const noteId = fieldId + '-note';
  const messageId = fieldId + '-message';
  const describedBy = helpId + ' ' + noteId;
  const displayText = displayOf(field);
  const unit = make('div', 'jzf-unit');
  unit.dataset.path = field.path;
  const row = make('fieldset', 'jzf-rows');
  row.setAttribute('aria-describedby', describedBy);
  const tag = make('span', 'jzf-tag ' + (field.required ? 'jzf-tag-required' : 'jzf-tag-optional'));
  tag.textContent = field.required ? t('required') : t('optional');
  const legend = document.createElement('legend');
  legend.append(...labelNodes(field, displayText), tag);
  const help = make('small', 'jzf-help');
  help.id = helpId;
  help.textContent = field.help || '';
  help.hidden = !field.help;
  const list = make('div', 'jzf-rows-list');
  const add = make('button', 'jzf-row-add');
  add.type = 'button';
  add.id = fieldId + '-add';
  const note = make('div', 'jzf-note');
  note.id = noteId;
  note.hidden = true;
  const message = make('div', 'jzf-message');
  message.id = messageId;
  message.dataset.msg = field.path;
  row.append(legend, help, list, add, note, message);
  const followups = make('div', 'jzf-followups');
  followups.dataset.followups = '';
  followups.hidden = true;
  unit.append(row, followups);

  const rows = {
    list,
    add,
    columns: Array.isArray(control.columns) ? control.columns : [],
    item: control.item || displayText,
    min: Math.max(0, Number(control.min_rows) || 0),
    max: Math.max(1, Number(control.max_rows) || 200),
    fieldId,
    serial: 0,
    items: [],
    disabled: false,
    problems: []
  };
  const ui = {
    field, unit, row, followups, controlWrap: list, control: null, radios: null, yesNoFieldset: null,
    focusId: add.id, tag, help, note, msg: message, displayText, parentPath: null, describedBy,
    messageId, containerGroup: field.group || '', subgroups: new Map(), compound: null,
    partLabel: '', datalist: false, error: '', skipOffer: false, rows, interacted: false,
    announceName: displayText
  };
  fieldUI.set(field.path, ui);

  const draft = rawForField(field);
  const initial = Array.isArray(draft) ? draft : [];
  const count = Math.min(rows.max, Math.max(rows.min, initial.length, field.required ? 1 : 0));
  for (let i = 0; i < count; i++) {
    const item = buildRowItem(ui, initial[i] || null);
    rows.items.push(item);
    list.append(item.el);
  }
  renumberRows(ui);
  syncRows(ui);
  add.addEventListener('click', () => rowsAdd(ui));
  return ui;
}

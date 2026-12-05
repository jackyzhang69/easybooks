// Steps: a long form is shown one step at a time. model.steps is
// [{ title, groups: [group key, ...] }]; with no steps nothing here has any effect.
// Every field stays in the page, so values, rules and Send behave as on one page.

let stepIndex = 0;
let pendingStep = null;
let stepsUI = null;
let backButton = null;
let onStepChangedHook = null;

function stepsActive() {
  return stepsUI !== null;
}

function shownSteps() {
  return stepsUI ? stepsUI.shown : [];
}

function isLastShownStep() {
  const shown = shownSteps();
  for (let index = shown.length - 1; index >= 0; index--) {
    if (shown[index]) return index === stepIndex;
  }
  return true;
}

function sendLabel() {
  return stepsActive() && !isLastShownStep() ? t('next') : t('send');
}

function ensureBackButton() {
  if (backButton) return;
  backButton = make('button', '', t('back'));
  backButton.type = 'button';
  backButton.id = 'jzf-back';
  backButton.setAttribute('enterkeyhint', 'previous');
  backButton.hidden = true;
  const bar = sendButton.parentNode;
  let wrap = bar.querySelector('.jzf-action-buttons');
  if (!wrap) {
    wrap = make('div', 'jzf-action-buttons');
    bar.insertBefore(wrap, sendButton);
    wrap.append(sendButton);
  }
  wrap.insertBefore(backButton, sendButton);
  backButton.addEventListener('click', stepsBack);
}

// A step is worth showing while it holds a visible question (or the already-answered card).
function stepHasVisibleField(section) {
  return containsVisibleField(section) || Boolean(section.querySelector('.jzf-answered-only'));
}

// Called by render() once the groups are placed and before the form replaces the old one.
function stepsRender(form) {
  const steps = Array.isArray(model.steps) ? model.steps : [];
  if (!steps.length) {
    stepsUI = null;
    if (backButton) backButton.hidden = true;
    sendButton.removeAttribute('enterkeyhint');
    if (!busy) sendButton.textContent = t('send');
    return;
  }
  ensureBackButton();
  const nav = make('nav');
  nav.id = 'jzf-steps';
  nav.setAttribute('aria-label', 'Progress');
  const list = document.createElement('ol');
  nav.append(list);
  const sections = [];
  const items = [];
  const titles = [];
  const placed = new Set();
  steps.forEach((step, index) => {
    const section = make('section', 'jzf-step');
    section.dataset.step = String(index);
    const heading = make('h2', 'jzf-step-title');
    heading.id = 'jzf-step-title-' + index;
    heading.tabIndex = -1;
    section.setAttribute('aria-labelledby', heading.id);
    section.append(heading);
    for (const key of (Array.isArray(step.groups) ? step.groups : [])) {
      const group = groupUIByKey.get(key);
      if (group && !placed.has(key)) {
        placed.add(key);
        section.append(group.fieldset);
      }
    }
    sections.push(section);
    titles.push(heading);
    items.push(list.appendChild(document.createElement('li')));
  });
  // Top-level cards that no step lists (e.g. "Already provided") close the last step.
  const last = sections[sections.length - 1];
  for (const child of Array.from(form.children)) {
    if (child.matches('fieldset.jzf-group')) last.append(child);
  }
  form.replaceChildren(nav, ...sections);

  if (pendingStep !== null) {
    stepIndex = pendingStep;
    pendingStep = null;
  }
  stepIndex = Math.min(Math.max(Number(stepIndex) || 0, 0), steps.length - 1);
  stepsUI = { nav, items, sections, titles, steps, shown: steps.map(() => true) };
}

// Re-evaluates which steps have anything to show and repaints list, headings and buttons.
function stepsRefresh() {
  if (!stepsUI) return;
  const { items, sections, titles, steps } = stepsUI;
  const shown = sections.map(stepHasVisibleField);
  stepsUI.shown = shown;
  if (!shown[stepIndex]) {
    let target = -1;
    for (let index = stepIndex + 1; index < shown.length && target < 0; index++) if (shown[index]) target = index;
    for (let index = stepIndex - 1; index >= 0 && target < 0; index--) if (shown[index]) target = index;
    if (target >= 0) stepIndex = target;
  }
  const total = shown.filter(Boolean).length;
  let position = 0;
  sections.forEach((section, index) => {
    if (shown[index]) position++;
    section.hidden = index !== stepIndex || !shown[index];
    const item = items[index];
    item.hidden = !shown[index];
    item.textContent = steps[index].title + (index < stepIndex ? ' ' + t('completed') : '');
    if (index === stepIndex) item.setAttribute('aria-current', 'step');
    else item.removeAttribute('aria-current');
    titles[index].textContent = t('step_of', { n: position, total, title: steps[index].title });
  });
  const first = shown.indexOf(true);
  backButton.hidden = stepIndex <= first;
  const last = isLastShownStep();
  sendButton.setAttribute('enterkeyhint', last ? 'send' : 'next');
  if (!busy) sendButton.textContent = last ? t('send') : t('next');
}

function stepNeighbour(direction) {
  const shown = shownSteps();
  for (let index = stepIndex + direction; index >= 0 && index < shown.length; index += direction) {
    if (shown[index]) return index;
  }
  return -1;
}

// options.focus: move to the step heading, scroll to the top and announce the step.
function showStep(index, options) {
  if (!stepsUI || index < 0 || index >= stepsUI.sections.length) return;
  const changed = index !== stepIndex;
  stepIndex = index;
  stepsRefresh();
  if (options && options.focus) {
    summaryEl.hidden = true;
    const form = formEl();
    if (form) form.scrollIntoView({ block: 'start' });
    const heading = stepsUI.titles[stepIndex];
    heading.focus({ preventScroll: true });
    const total = stepsUI.shown.filter(Boolean).length;
    const position = stepsUI.shown.slice(0, stepIndex + 1).filter(Boolean).length;
    announce(t('step_announce', { n: position, total, title: stepsUI.steps[stepIndex].title }));
  }
  if (changed && onStepChangedHook) onStepChangedHook(stepIndex);
}

// Make the step holding `element` the showing one (summary links, focus targets).
function stepsReveal(element) {
  if (!stepsUI) return;
  const section = element.closest('section.jzf-step');
  if (!section) return;
  const index = Number(section.dataset.step);
  if (index !== stepIndex) showStep(index, { focus: false });
}

function stepsBack() {
  const previous = stepNeighbour(-1);
  if (previous >= 0) showStep(previous, { focus: true });
}

// Next validates this step only; blanks that may be skipped never block it.
function stepsNext() {
  const next = stepNeighbour(1);
  if (next < 0) return;
  const section = stepsUI.sections[stepIndex];
  const problems = collectProblems([], ui => section.contains(ui.row));
  // A blank that may be skipped is not an error yet: take its message back.
  for (const ui of fieldUI.values()) {
    if (ui.skipOffer && section.contains(ui.row)) clearFieldError(ui);
  }
  if (problems.blockers.length) {
    showProblems({ blockers: problems.blockers, skippable: [], globalMessages: [] });
    return;
  }
  summaryEl.hidden = true;
  showStep(next, { focus: true });
}

// Send acts as Next until the last shown step. True when the click was consumed.
function advanceStep() {
  if (!stepsActive() || isLastShownStep()) return false;
  stepsNext();
  return true;
}

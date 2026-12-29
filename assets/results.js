import {
  formatCount, formatDay, formatExact, formatFull, formatNumber, formatShort, h, isToday, plural,
} from './page.js';

const LEVELS = {
  error: /^(error|err|fatal|critical|panic)$/i,
  warn: /^(warn|warning)$/i,
  info: /^(info|notice)$/i,
  debug: /^(debug|trace)$/i,
};
const levelOf = (text) => Object.keys(LEVELS).find((level) => LEVELS[level].test(text)) ?? 'other';

/** These have a column of their own. */
const SHOWN = new Set(['level', 'service', 'message']);

const byFields = (fields) =>
  Object.entries(fields).filter(([name]) => !SHOWN.has(name)).map(([name, value]) => `${name}=${value}`).join('  ');

const details = (event, { onFilter, onTrace }) => {
  const copy = h('button', {
    type: 'button',
    async onclick() {
      const text = JSON.stringify({ time: new Date(event.time).toISOString(), ...event.fields }, null, 2);
      copy.textContent = await navigator.clipboard.writeText(text).then(() => 'Copied', () => 'Could not copy');
    },
  }, 'Copy as JSON');
  return h(
    'div',
    { class: 'details' },
    h('p', {}, h('time', { datetime: new Date(event.time).toISOString() }, formatFull(event.time)),
      event.fields.trace === undefined
        ? null
        : h('button', { type: 'button', onclick: () => onTrace(event.fields.trace) }, 'Show whole trace'),
      copy),
    h('table', {}, h('tbody', {}, Object.entries(event.fields).map(([name, value]) =>
      h('tr', {},
        h('th', { scope: 'row' }, name),
        h('td', { class: 'acts' },
          h('button', { type: 'button', title: 'Only events with this value', 'aria-label': `Only ${name} = ${value}`, onclick: () => onFilter(name, value) }, '='),
          h('button', { type: 'button', title: 'Only events without this value', 'aria-label': `Without ${name} = ${value}`, onclick: () => onFilter(name, value, true) }, '≠')),
        h('td', {}, String(value)))))),
  );
};

/** One line, which opens to show all fields. */
export const eventRow = (event, actions) => {
  const { level, service, message } = event.fields;
  const item = h('li', {});
  const line = h(
    'button',
    {
      type: 'button',
      class: 'event',
      'aria-expanded': 'false',
      onclick() {
        const isOpen = line.getAttribute('aria-expanded') === 'true';
        line.setAttribute('aria-expanded', String(!isOpen));
        if (isOpen) item.lastChild.remove();
        else item.append(details(event, actions));
      },
    },
    h('span', { class: 'when' }, isToday(event.time) ? null : h('small', {}, formatDay(event.time)), formatExact(event.time)),
    h('span', { class: `level level-${levelOf(String(level ?? ''))}` }, String(level ?? '–')),
    h('span', { class: 'service' }, String(service ?? '')),
    h('span', { class: 'message' }, message === undefined ? null : String(message), h('small', {}, byFields(event.fields))),
  );
  item.append(line);
  return item;
};

export const groupName = (key) =>
  key.length === 0 ? 'All events' : key.map((part) => (part === null ? '(none)' : part === '' ? '(empty)' : String(part))).join(' · ');

/** All groups. Choosing one shows its events. */
export const resultTable = ({ by, aggregates, groups, total_groups: total }, colors, onOpen) => {
  const most = Math.max(...groups.map(({ values }) => Math.abs(values[0] ?? 0)), 0);
  const names = by.length > 0 ? by : ['Group'];
  return [
    h('div', { class: 'scroll' }, h('table', {},
      h('thead', {}, h('tr', {},
        names.map((name) => h('th', { scope: 'col' }, name)),
        aggregates.map((name) => h('th', { scope: 'col', class: 'number' }, name)),
        h('td', { class: 'bar' }))),
      h('tbody', {}, groups.map((group) => {
        const share = h('i', {});
        share.style.width = `${most > 0 ? (Math.max(0, group.values[0] ?? 0) / most) * 100 : 0}%`;
        const color = colors.get(groupName(group.key));
        const cells = by.length > 0 ? group.key : [undefined];
        return h('tr', {},
          cells.map((part, i) => {
            const text = part === undefined ? 'All events' : groupName([part]);
            const mark = i === 0 ? h('i', { class: color === undefined ? 'swatch' : `swatch back-${color}` }) : null;
            if (i > 0) return h('td', {}, text);
            const open = h('button', { type: 'button', title: 'Show these events', onclick: () => onOpen(by, group.key) }, text);
            return h('th', { scope: 'row' }, mark, open);
          }),
          group.values.map((value) => h('td', { class: 'number' }, value === null ? '–' : formatNumber(value))),
          h('td', { class: 'bar', 'aria-hidden': 'true' }, share));
      })))),
    total > groups.length ? h('p', { class: 'note' }, `The first ${formatCount(groups.length)} of ${plural(total, 'group')}`) : null,
  ].filter(Boolean);
};

/** What somebody has opened or closed, for as long as the page is open. */
const opened = new Map([['level', true], ['service', true], ['region', true], ['route', true], ['status', true]]);

const share = (part, all) => Math.max(1, Math.round((part / all) * 100));

export const fieldList = (facets, matched, onFilter) =>
  facets.map(({ field, events, different, values, range }) => {
    const isListed = values.length > 0;
    const note = isListed ? formatCount(different) : range ? 'numbers' : 'varied';
    return h(
      'details',
      { open: opened.get(field) ?? false, ontoggle: (event) => opened.set(field, event.target.open) },
      h('summary', {}, h('span', {}, field), h('small', { title: isListed ? 'Different values' : undefined }, note)),
      isListed
        ? h('ul', {}, values.map(([value, count]) => {
            const bar = h('i', {});
            bar.style.width = `${(count / values[0][1]) * 100}%`;
            return h('li', {}, h('button', { type: 'button', title: `Only ${field} = ${value}`, onclick: () => onFilter(field, value) },
              bar, h('span', {}, value === '' ? '(empty)' : String(value)), h('em', {}, formatShort(count))));
          }))
        : h('p', {}, range ? `${formatNumber(range[0])} to ${formatNumber(range[1])}` : 'Too many different values to list'),
      different > values.length && isListed ? h('p', {}, `and ${formatCount(different - values.length)} more`) : null,
      share(events, matched) < 100 ? h('p', {}, `In ${share(events, matched)}% of the events`) : null,
    );
  });

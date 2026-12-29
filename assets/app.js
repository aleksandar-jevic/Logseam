import { Histogram, Lines } from './charts.js';
import { $, formatBytes, formatCount, formatSpan, h, load, plural } from './page.js';
import { addCondition, hasTable, paint, withoutTable } from './query.js';
import { eventRow, fieldList, groupName, resultTable } from './results.js';

const MINUTE = 60_000;
const RANGES = [
  ['15 min', 15 * MINUTE],
  ['1 hour', 60 * MINUTE],
  ['6 hours', 360 * MINUTE],
  ['All', 0],
];
const EXAMPLES = [
  ['Errors by region', 'level = error | count by region'],
  ['Slow payments', 'service = payments and duration_ms > 2000'],
  ['Response times', 'has route | p95(duration_ms), avg(duration_ms), count by route'],
  ['Lost sales', 'service = checkout and level = error | sum(amount), count by region'],
  ['Releases', 'service = deploy'],
];
const PAGE = 100;
const MOST_EVENTS = 1000;
const MOST_LIVE_ROWS = 400;
const REFRESH = 4000;

/** What is shown. All of it is in the address too, so it can be shared, and "back" works. */
let view;
/** The answer on the page, and the events in it. */
let shown = null;
let running = null;
let following = null;
/** The colours of the lines. A group keeps its colour while numbers change. */
let colors = new Map();

const readAddress = () => {
  const parameters = new URLSearchParams(location.search);
  const [from, to] = [Number(parameters.get('from')), Number(parameters.get('to'))];
  const last = Number(parameters.get('last') ?? 60) * MINUTE;
  return {
    query: parameters.get('q') ?? '',
    last: RANGES.some(([, range]) => range === last) ? last : 60 * MINUTE,
    zoom: from > 0 && to > from ? { from, to } : null,
    limit: PAGE,
  };
};

const writeAddress = () => {
  const parameters = new URLSearchParams();
  if (view.query) parameters.set('q', view.query);
  if (view.zoom) {
    parameters.set('from', view.zoom.from);
    parameters.set('to', view.zoom.to);
  }
  parameters.set('last', view.last / MINUTE);
  const address = `/?${parameters}`;
  if (address !== location.pathname + location.search) history.pushState(null, '', address);
};

const bounds = () => {
  if (view.zoom) return view.zoom;
  const now = Date.now();
  return view.last > 0 ? { from: now - view.last, to: now + 1 } : {};
};

const paintQuery = (problem) => {
  const { value } = $('query');
  let at = 0;
  $('painted').replaceChildren(
    ...paint(value).flatMap(({ text, kind }) => {
      const start = at;
      at += text.length;
      const className = kind && `q-${kind}`;
      const isWrong = problem && start < problem.end && at > problem.start;
      return h('span', { class: `${className} ${isWrong ? 'wrong' : ''}` }, text);
    }),
    // Something is missing at the very end.
    ...(problem && problem.start >= value.length ? [h('span', { class: 'wrong' }, '\u00a0\u00a0')] : []),
  );
  $('painted').scrollLeft = $('query').scrollLeft;
};

const showProblem = (problem) => {
  $('problem').textContent = problem?.message ?? '';
  $('query').setAttribute('aria-invalid', String(problem?.start !== undefined));
  paintQuery(problem?.start === undefined ? undefined : problem);
  document.body.classList.toggle('is-stale', Boolean(problem));
};

const showControls = () => {
  if ($('query').value !== view.query) $('query').value = view.query;
  $('ranges').replaceChildren(
    ...RANGES.map(([name, last]) =>
      h('button', { type: 'button', 'aria-pressed': String(!view.zoom && view.last === last), onclick: () => go({ last, zoom: null }) }, name)),
    ...(view.zoom
      ? [h('button', { type: 'button', class: 'zoom', 'aria-pressed': 'true', title: 'Back to the whole range', onclick: () => go({ zoom: null }) },
          formatSpan(view.zoom.from, view.zoom.to), h('span', { 'aria-hidden': 'true' }, '×'))]
      : []),
  );
  $('live').setAttribute('aria-pressed', String(following !== null));
};

const onFilter = (field, value, isExcluded) => go({ query: addCondition(view.query, field, value, isExcluded) });

/** Everything that belongs together, whenever it was. */
const onTrace = (trace) => go({ query: addCondition('', 'trace', trace), last: 0, zoom: null });

const onOpen = (fields, key) =>
  go({ query: fields.reduce((query, field, i) => addCondition(query, field, key[i]), withoutTable(view.query)) });

const assignColors = (names) => {
  const kept = new Map([...colors].filter(([name]) => names.includes(name)));
  const free = [0, 1, 2, 3, 4].filter((color) => ![...kept.values()].includes(color));
  names.filter((name) => !kept.has(name)).forEach((name) => kept.set(name, free.shift()));
  colors = kept;
};

/** Bars that are only partly inside the time range would look like a sudden drop. */
const onlyWhole = ({ start, step }, { from = -Infinity, to = Infinity }, last) => (value, i) =>
  start + i * step < from || start + (i + 1) * step > Math.min(to, last + 1) ? null : value;

const showCharts = (answer, range) => {
  const { table, histogram: bars } = answer;
  $('table').hidden = !table || answer.matched === 0;
  const followed = (table?.groups ?? []).filter((group) => group.over_time);
  const hasTime = followed.length > 0 && bars.bars.length > 2;
  $('lines-panel').hidden = !hasTime;
  histogram.update(bars, hasTime);
  if (!table) return;

  assignColors(followed.map(({ key }) => groupName(key)));
  $('table').replaceChildren(...resultTable(table, hasTime ? colors : new Map(), onOpen));
  if (!hasTime) return;
  const [first] = table.aggregates;
  const more = table.total_groups > followed.length ? `, the first ${followed.length} of ${formatCount(table.total_groups)} groups` : '';
  $('lines-title').textContent = `${first} over time${more}`;
  const keep = onlyWhole(bars, range, Date.now());
  lines.update(bars, followed.map(({ key, over_time: values }) => ({
    name: groupName(key),
    color: colors.get(groupName(key)),
    values: values.map(keep),
  })));
};

const showLegend = ({ levels, bars }) => {
  const isThere = (i) => bars.some((bar) => bar[i] > 0);
  $('legend').replaceChildren(
    ...levels.flatMap((level, i) => (isThere(i) ? [h('li', {}, h('i', { class: `back-${level}` }), level)] : [])),
  );
};

const showSummary = ({ matched, searched, took_ms: took, blocks, skipped_blocks: skipped }) => {
  $('summary').replaceChildren(
    h('b', {}, plural(matched, 'event')),
    h('span', {}, `found among ${formatCount(searched)} in ${took} ms`),
    ...(blocks > 0 ? [h('span', { title: 'Each block knows roughly what it holds, so many need no reading' }, `${formatCount(skipped)} of ${plural(blocks, 'block')} skipped`)] : []),
  );
};

const showEvents = (events) => {
  $('events').replaceChildren(...events.map((event) => eventRow(event, { onFilter, onTrace })));
};

/** Asks the server and shows the answer. While following live, new rows come in another way. */
const run = async ({ isRefresh = false } = {}) => {
  running?.abort();
  const { signal } = (running = new AbortController());
  const range = bounds();
  const parameters = { q: view.query, ...range };
  const busy = setTimeout(() => document.body.classList.add('is-busy'), 250);
  try {
    const [answer, facets] = await Promise.all([
      load('/api/search', { ...parameters, events: hasTable(view.query) || isRefresh ? 0 : view.limit }, signal),
      load('/api/fields', parameters, signal),
    ]);
    showProblem(null);
    showCharts(answer, range);
    showSummary(answer);
    showLegend(answer.histogram);
    $('field-list').replaceChildren(...fieldList(facets, answer.matched, onFilter));
    $('nothing').hidden = answer.matched > 0;
    $('events-panel').hidden = Boolean(answer.table);
    if (!isRefresh) {
      showEvents(answer.events);
      shown = answer;
    }
    $('more').hidden = following !== null || shown.events.length < view.limit || view.limit >= MOST_EVENTS || answer.matched <= view.limit;
    return true;
  } catch (problem) {
    if (problem.name !== 'AbortError') {
      showProblem(problem instanceof TypeError ? new Error('The server does not answer') : problem);
    }
    return false;
  } finally {
    clearTimeout(busy);
    if (running?.signal === signal) document.body.classList.remove('is-busy');
  }
};

const stopFollowing = () => {
  following?.source?.close();
  clearInterval(following?.timer);
  following = null;
};

/** Shows new events as they come in. */
const follow = async () => {
  stopFollowing();
  const mine = { source: null, timer: null };
  following = mine;
  showControls();

  const add = (events) => {
    const list = $('events');
    list.prepend(...events.toReversed().map((event) => {
      const row = eventRow(event, { onFilter, onTrace });
      row.classList.add('is-new');
      return row;
    }));
    while (list.children.length > MOST_LIVE_ROWS) list.lastChild.remove();
  };
  // Listening starts before the search, so nothing falls between the two. What both have is shown once.
  let early = [];
  if (!hasTable(view.query)) {
    mine.source = new EventSource(`/api/live?${new URLSearchParams({ q: view.query })}`);
    mine.source.onmessage = ({ data }) => {
      const events = JSON.parse(data);
      if (early) early.push(...events);
      else add(events);
    };
    mine.source.addEventListener('missed', () => {
      $('problem').textContent = 'Events come in faster than this page can show them. Some are left out below.';
    });
    await new Promise((resolve) => {
      mine.source.onopen = resolve;
      mine.source.onerror = resolve;
    });
  }
  if (following !== mine) return;
  await run();
  if (following !== mine) return;
  const known = new Set(shown?.events.map((event) => JSON.stringify(event)));
  add(early.filter((event) => !known.has(JSON.stringify(event))));
  early = null;
  mine.timer = setInterval(() => {
    if (!document.hidden) run({ isRefresh: true });
  }, REFRESH);
};

/** Changes what is shown. */
const go = (change) => {
  if (change.query !== undefined && change.query !== view.query) colors = new Map();
  view = { ...view, limit: PAGE, ...change };
  // A fixed range in the past gets no new events.
  if (view.zoom) stopFollowing();
  writeAddress();
  showControls();
  paintQuery();
  if (following) follow();
  else run();
};

const showStats = async () => {
  const { events, bytes_on_disk: bytes } = await load('/api/stats', {});
  $('stats').textContent = `${plural(events, 'event')}, ${formatBytes(bytes)} on disk`;
};

const histogram = new Histogram($('histogram'), (from, to) => go({ zoom: { from, to } }));
const lines = new Lines($('lines'));

$('examples').append(...EXAMPLES.map(([name, query]) => h('button', { type: 'button', title: query, onclick: () => go({ query }) }, name)));
$('search').addEventListener('submit', (event) => {
  event.preventDefault();
  go({ query: $('query').value.trim() });
});
$('query').addEventListener('input', () => paintQuery());
$('query').addEventListener('scroll', () => {
  $('painted').scrollLeft = $('query').scrollLeft;
});
$('live').addEventListener('click', () => {
  if (following) {
    stopFollowing();
    go({});
  } else {
    view = { ...view, zoom: null };
    writeAddress();
    follow();
  }
});
$('more').addEventListener('click', () => {
  view.limit = Math.min(MOST_EVENTS, view.limit * 2 + PAGE);
  run();
});
addEventListener('popstate', () => {
  stopFollowing();
  view = readAddress();
  showControls();
  run();
});
addEventListener('keydown', (event) => {
  if (event.key === '/' && !event.target.closest('input') && !event.ctrlKey && !event.metaKey) {
    event.preventDefault();
    $('query').select();
  }
});

const isWide = matchMedia('(min-width: 900px)');
const placeFields = () => {
  $('fields').open = isWide.matches;
};
isWide.addEventListener('change', placeFields);
placeFields();

view = readAddress();
showControls();
paintQuery();
run();
showStats().catch(() => {});
setInterval(() => {
  if (!document.hidden) showStats().catch(() => {});
}, REFRESH);

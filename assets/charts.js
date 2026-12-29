import { formatCount, formatDay, formatMinute, formatNumber, formatSecond, formatShort, formatSpan, h, svg } from './page.js';

const DAY = 86_400_000;
const TICK_STEPS = [
  1, 5, 10, 50, 100, 500, 1000, 5000, 10_000, 30_000, 60_000, 300_000, 600_000, 900_000, 1_800_000, 3_600_000,
  7_200_000, 10_800_000, 21_600_000, 43_200_000, DAY, 2 * DAY, 7 * DAY, 14 * DAY, 28 * DAY, 91 * DAY, 364 * DAY,
];
const TOP = 8;
/** The same for both charts, so that the same time is at the same place in both. */
const LEFT = 48;
const BOTTOM = 22;
const ROOM_FOR_NAMES = 150;

/** Round numbers from zero to a bit more than the most. */
const scale = (most) => {
  const rough = Math.max(most, 1e-9) / 3;
  const power = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 5, 10].map((factor) => factor * power).find((candidate) => candidate >= rough);
  const ticks = [];
  for (let i = 0; (i - 1) * step < most; i += 1) ticks.push(i * step);
  return ticks;
};

const timeTicks = (start, end, width) => {
  const most = Math.max(3, Math.floor(width / 85));
  const step = TICK_STEPS.find((candidate) => (end - start) / candidate <= most) ?? TICK_STEPS.at(-1);
  // Full hours and days where the reader is, not in Greenwich.
  const offset = new Date(start).getTimezoneOffset() * 60_000;
  const format = step >= DAY ? formatDay : step >= 60_000 ? formatMinute : formatSecond;
  const ticks = [];
  for (let time = Math.ceil((start - offset) / step) * step + offset; time < end; time += step) {
    const isNewDay = step < DAY && formatMinute(time) === '00:00';
    ticks.push([time, isNewDay ? formatDay(time) : format(time)]);
  }
  return ticks;
};

/** What both charts have in common: axes, a pointer that finds the nearest bar, and a tooltip. */
class Chart {
  #tip = document.getElementById('tip');
  #active = null;

  constructor(place, height, right) {
    this.place = place;
    this.height = height;
    this.right = right;
    new ResizeObserver(() => this.draw()).observe(place);
  }

  show(data) {
    this.data = data;
    this.draw();
  }

  draw() {
    const width = this.place.clientWidth;
    if (!this.data || width === 0 || this.isBusy) return;
    const { start, step, bars } = this.data;
    const right = width < 560 ? 8 : this.right;
    this.isNarrow = width < 560;
    const ticks = scale(this.data.most);
    this.left = LEFT;
    this.inner = width - LEFT - right;
    this.x = (time) => this.left + ((time - start) / (step * bars)) * this.inner;
    const base = this.height - BOTTOM;
    this.base = base;
    this.y = (value) => base - (value / ticks.at(-1)) * (base - TOP);

    this.cursor = svg('g', { class: 'cursor' });
    this.svg = svg(
      'svg',
      { width, height: this.height, tabindex: 0, role: 'img', 'aria-label': this.label() },
      ticks.map((tick) => [
        svg('line', { class: tick === 0 ? 'baseline' : 'grid', x1: this.left, x2: width - right, y1: this.y(tick), y2: this.y(tick) }),
        svg('text', { x: this.left - 8, y: this.y(tick) + 4, 'text-anchor': 'end' }, formatShort(tick)),
      ]).flat(),
      timeTicks(start, start + step * bars, this.inner)
        .filter(([time]) => this.x(time) < width - 18)
        .map(([time, text]) => svg('text', { x: this.x(time), y: this.height - 5, 'text-anchor': 'middle' }, text)),
      this.marks(),
      this.cursor,
    );
    this.place.replaceChildren(this.svg);
    this.listen();
    if (this.#active !== null) this.point(Math.min(this.#active, bars - 1));
  }

  /** The bar under the pointer. */
  at(event) {
    const x = event.clientX - this.svg.getBoundingClientRect().left;
    const { bars } = this.data;
    return Math.min(bars - 1, Math.max(0, Math.floor(((x - this.left) / this.inner) * bars)));
  }

  listen() {
    this.svg.addEventListener('pointermove', (event) => this.point(this.at(event)));
    this.svg.addEventListener('pointerleave', () => this.leave());
    this.svg.addEventListener('blur', () => this.leave());
    this.svg.addEventListener('keydown', (event) => {
      const move = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
      if (move) {
        event.preventDefault();
        const from = this.#active ?? (move > 0 ? -1 : this.data.bars);
        this.point(Math.min(this.data.bars - 1, Math.max(0, from + move)));
      } else if (event.key === 'Escape') this.leave();
      else if (event.key === 'Enter' && this.#active !== null) this.choose?.(this.#active, this.#active);
    });
  }

  point(bar) {
    this.#active = bar;
    this.cursor.replaceChildren(...this.cursorAt(bar));
    const from = this.data.start + bar * this.data.step;
    this.#tip.replaceChildren(h('b', {}, formatSpan(from, from + this.data.step)), ...this.tooltip(bar));
    this.#tip.hidden = false;
    const chart = this.svg.getBoundingClientRect();
    const tip = this.#tip.getBoundingClientRect();
    const x = chart.left + this.x(from + this.data.step / 2);
    const left = x + 14 + tip.width > innerWidth - 8 ? x - 14 - tip.width : x + 14;
    const top = Math.max(8, Math.min(chart.top + TOP, innerHeight - tip.height - 8));
    this.#tip.style.transform = `translate(${Math.round(Math.max(8, left))}px, ${Math.round(top)}px)`;
  }

  leave() {
    if (this.#active === null) return;
    this.#active = null;
    this.#tip.hidden = true;
    this.cursor.replaceChildren();
  }
}

const row = (mark, name, value) => h('span', { class: 'tip-row' }, h('i', { class: mark }), h('span', {}, name), h('em', {}, value));

/** Events over time, by level. Dragging across it selects a time range. */
export class Histogram extends Chart {
  constructor(place, onSelect) {
    super(place, 132, 8);
    this.onSelect = onSelect;
  }

  /** With lines below, it leaves the same room on the right that they need for their names. */
  update({ start, step, levels, bars }, hasLines) {
    this.right = hasLines ? ROOM_FOR_NAMES : 8;
    const most = Math.max(...bars.map((bar) => bar.reduce((sum, count) => sum + count, 0)));
    this.show({ start, step, bars: bars.length, most, levels, counts: bars });
  }

  label() {
    return 'Events over time by level. Use the arrow keys to read it, and Enter to select a bar.';
  }

  marks() {
    const { start, step, counts, levels } = this.data;
    const width = Math.max(1, this.inner / counts.length - 2);
    return counts.flatMap((bar, i) => {
      let y = this.base;
      const x = this.x(start + i * step) + 1;
      // Errors are at the bottom, where their heights can be compared.
      return bar.flatMap((count, level) => {
        if (count === 0) return [];
        // Even a single error is worth a visible mark.
        const height = Math.max(2, this.base - this.y(count));
        y -= height;
        const gap = height > 4 ? 1 : 0;
        return svg('rect', { class: `fill-${levels[level]}`, x, y: y + gap, width, height: height - gap });
      });
    });
  }

  cursorAt(bar) {
    const { start, step } = this.data;
    const [from, to] = this.dragged === undefined ? [bar, bar] : [Math.min(this.dragged, bar), Math.max(this.dragged, bar)];
    const x = this.x(start + from * step);
    return [svg('rect', { class: 'selected', x, y: TOP, width: this.x(start + (to + 1) * step) - x, height: this.base - TOP })];
  }

  tooltip(bar) {
    const counts = this.data.counts[bar];
    const rows = this.data.levels.map((level, i) => (counts[i] ? row(`back-${level}`, level, formatCount(counts[i])) : null));
    return rows.some(Boolean) ? rows.filter(Boolean) : [row('', 'No events', '')];
  }

  choose(from, to) {
    const { start, step } = this.data;
    this.leave();
    this.onSelect(start + from * step, start + (to + 1) * step);
  }

  listen() {
    super.listen();
    const stop = () => {
      this.dragged = undefined;
      this.isBusy = false;
    };
    this.svg.addEventListener('pointerdown', (event) => {
      if (event.button !== 0) return;
      this.svg.setPointerCapture(event.pointerId);
      this.dragged = this.at(event);
      this.pressedAt = event.clientX;
      // A new drawing would pull the chart away from under the pointer.
      this.isBusy = true;
    });
    this.svg.addEventListener('pointerup', (event) => {
      const { dragged, pressedAt } = this;
      const to = this.at(event);
      stop();
      if (dragged === undefined) return;
      if (Math.abs(event.clientX - pressedAt) > 5) this.choose(Math.min(dragged, to), Math.max(dragged, to));
      else this.draw();
    });
    this.svg.addEventListener('pointercancel', stop);
  }
}

/** A line for each of the largest groups. */
export class Lines extends Chart {
  constructor(place) {
    super(place, 210, ROOM_FOR_NAMES);
  }

  /** Each series has a name, a colour from 0 to 4, and a value or null for every bar. */
  update({ start, step }, series) {
    const all = series.flatMap(({ values }) => values).filter((value) => value !== null);
    this.show({ start, step, bars: series[0]?.values.length ?? 0, most: Math.max(0, ...all), series });
  }

  label() {
    return `Over time: ${this.data.series.map(({ name }) => name).join(', ')}. The table below has the totals.`;
  }

  middle(bar) {
    return this.x(this.data.start + (bar + 0.5) * this.data.step);
  }

  marks() {
    const { series } = this.data;
    const ends = [];
    const lines = series.flatMap(({ name, color, values }) => {
      let path = '';
      const dots = [];
      let last = null;
      values.forEach((value, i) => {
        if (value === null) return;
        const isStart = (values[i - 1] ?? null) === null;
        path += `${isStart ? 'M' : 'L'}${this.middle(i).toFixed(1)} ${this.y(value).toFixed(1)}`;
        // A line with one end only would be invisible.
        if (isStart && (values[i + 1] ?? null) === null) {
          dots.push(svg('circle', { class: `dot-${color}`, cx: this.middle(i), cy: this.y(value), r: 2.5 }));
        }
        last = this.y(value);
      });
      if (last !== null) ends.push({ name, color, y: last, at: last });
      return [svg('path', { class: `line-${color}`, d: path }), ...dots];
    });
    return this.isNarrow ? lines : [...lines, ...this.names(ends)];
  }

  /** The names at the ends of the lines, moved apart where they would overlap. */
  names(ends) {
    const HEIGHT = 16;
    ends.sort((a, b) => a.at - b.at);
    ends.forEach((end, i) => {
      if (i > 0) end.at = Math.max(end.at, ends[i - 1].at + HEIGHT);
    });
    let lowest = this.base;
    for (const end of ends.toReversed()) {
      end.at = Math.min(end.at, lowest);
      lowest = end.at - HEIGHT;
    }
    const x = this.left + this.inner;
    return ends.flatMap(({ name, color, y, at }) => [
      svg('path', { class: `line-${color} thin`, d: `M${x + 2} ${y.toFixed(1)}L${x + 12} ${at.toFixed(1)}` }),
      svg('text', { class: 'name', x: x + 17, y: at + 4 }, name.length > 19 ? `${name.slice(0, 18)}…` : name),
    ]);
  }

  cursorAt(bar) {
    const x = this.middle(bar);
    return [
      svg('line', { class: 'crosshair', x1: x, x2: x, y1: TOP, y2: this.base }),
      ...this.data.series
        .filter(({ values }) => values[bar] !== null)
        .map(({ color, values }) => svg('circle', { class: `dot-${color} ring`, cx: x, cy: this.y(values[bar]), r: 4 })),
    ];
  }

  tooltip(bar) {
    return this.data.series.map(({ name, color, values }) =>
      row(`back-${color}`, name, values[bar] === null ? '–' : formatNumber(values[bar])),
    );
  }
}

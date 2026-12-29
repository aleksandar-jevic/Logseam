// Small helpers for building the page and for writing numbers and times.

export const $ = (id) => document.getElementById(id);

const build = (element, properties, children) => {
  for (const [name, value] of Object.entries(properties ?? {})) {
    if (name.startsWith('on')) element.addEventListener(name.slice(2), value);
    else if (value === true) element.setAttribute(name, '');
    else if (value !== undefined && value !== null && value !== false) element.setAttribute(name, value);
  }
  // Text is only ever added as text, never as HTML. Log lines can contain anything.
  element.append(...children.flat().filter((child) => child !== null && child !== undefined));
  return element;
};

export const h = (tag, properties, ...children) => build(document.createElement(tag), properties, children);

export const svg = (tag, properties, ...children) =>
  build(document.createElementNS('http://www.w3.org/2000/svg', tag), properties, children);

const whole = new Intl.NumberFormat('en-US');
const compact = new Intl.NumberFormat('en-US', { notation: 'compact', maximumFractionDigits: 1 });
const precise = new Intl.NumberFormat('en-US', { maximumSignificantDigits: 4 });

export const formatCount = (count) => whole.format(count);
export const formatShort = (number) => compact.format(number);
export const formatNumber = (number) =>
  Number.isInteger(number) || Math.abs(number) >= 1000 ? whole.format(Math.round(number)) : precise.format(number);
export const plural = (count, word) => `${formatCount(count)} ${word}${count === 1 ? '' : 's'}`;

export const formatBytes = (bytes) => {
  const units = ['bytes', 'kB', 'MB', 'GB', 'TB'];
  let unit = 0;
  for (; bytes >= 1000 && unit < units.length - 1; unit += 1) bytes /= 1000;
  return `${bytes < 10 && unit > 0 ? bytes.toFixed(1) : Math.round(bytes)} ${units[unit]}`;
};

const time = (options) => {
  const format = new Intl.DateTimeFormat('en-GB', options);
  return (ms) => format.format(ms);
};
const clock = { hour: '2-digit', minute: '2-digit' };
const exact = { ...clock, second: '2-digit', fractionalSecondDigits: 3 };

export const formatDay = time({ day: 'numeric', month: 'short' });
export const formatMinute = time(clock);
export const formatSecond = time({ ...clock, second: '2-digit' });
export const formatExact = time(exact);
export const formatFull = time({ weekday: 'short', day: 'numeric', month: 'short', year: 'numeric', ...exact });

export const isToday = (ms) => new Date(ms).toDateString() === new Date().toDateString();

/** "14:02 – 14:20", with the day if it isn't today, and with seconds if they matter. */
export const formatSpan = (from, to) => {
  const format = to - from < 120_000 || from % 60_000 !== 0 ? formatSecond : formatMinute;
  const day = (ms) => (isToday(from) && isToday(to) ? '' : `${formatDay(ms)}, `);
  const isOneDay = new Date(from).toDateString() === new Date(to).toDateString();
  return `${day(from)}${format(from)} – ${isOneDay ? '' : day(to)}${format(to)}`;
};

/** An answer from the server. Throws the server's explanation if it says no. */
export const load = async (path, parameters, signal) => {
  const response = await fetch(`${path}?${new URLSearchParams(parameters)}`, { signal });
  const body = await response.json().catch(() => ({}));
  if (response.ok) return body;
  throw Object.assign(new Error(body.detail ?? `The server answered with ${response.status}`), {
    start: body.start,
    end: body.end,
  });
};

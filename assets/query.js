// What the page needs to know about the query language: enough to colour it, and to add a condition.
// The server does the real parsing.

const TOKEN = /\s+|"(?:\\.|[^"\\])*"?|[()|,~]|[=<>!]=?|[^\s()|,~=<>!"]+/g;
const KEYWORD = /^(and|or|not|has|by|limit)$/i;
const FUNCTION = /^(count|sum|avg|min|max|p\d{1,2})$/i;
const OPERATOR = /^([=<>!]=?|~)$/;
const NUMBER = /^-?\d+(\.\d+)?$/;

const split = (query) => query.match(TOKEN) ?? [];

/** Pieces of the query with the kind of each, which together are the query again. */
export const paint = (query) => {
  const pieces = split(query);
  const next = (i) => pieces.slice(i + 1).find((piece) => piece.trim());
  const previous = (i) => pieces.slice(0, i).findLast((piece) => piece.trim());
  let isTable = false;
  return pieces.map((text, i) => {
    let kind = '';
    if (text === '|') {
      isTable = true;
      kind = 'mark';
    } else if (text.startsWith('"')) kind = 'text';
    else if (OPERATOR.test(text)) kind = 'mark';
    else if (OPERATOR.test(next(i) ?? '')) kind = 'field';
    else if (KEYWORD.test(text)) kind = 'word';
    else if (/^has$/i.test(previous(i) ?? '')) kind = 'field';
    else if (isTable && FUNCTION.test(text)) kind = 'word';
    else if (NUMBER.test(text)) kind = 'number';
    else if (isTable && /^[^(),]/.test(text) && text.trim()) kind = 'field';
    return { text, kind };
  });
};

const write = (value) => {
  if (typeof value === 'number') return String(value);
  // Quotes also keep the text "500" apart from the number.
  const isPlain = /^[A-Za-z_][\w./-]*$/.test(value) && !KEYWORD.test(value);
  return isPlain ? value : `"${value.replace(/["\\]/g, '\\$&')}"`;
};

const parts = (query) => {
  const pieces = split(query);
  const pipe = pieces.indexOf('|');
  return pipe < 0
    ? [query.trim(), '']
    : [pieces.slice(0, pipe).join('').trim(), pieces.slice(pipe).join('').trim()];
};

export const hasTable = (query) => split(query).includes('|');
export const withoutTable = (query) => parts(query)[0];

/** The query with one more condition. A value of null stands for not having the field at all. */
export const addCondition = (query, field, value, isExcluded = false) => {
  let condition = `${field} ${isExcluded ? '!=' : '='} ${write(value ?? '')}`;
  if (value === null) condition = isExcluded ? `has ${field}` : `not has ${field}`;

  const [filter, table] = parts(query);
  const pieces = split(filter);
  if (pieces.length > 0 && filter.includes(condition)) return query;
  const first = pieces.some((piece) => /^or$/i.test(piece)) ? `(${filter})` : filter;
  return [first && `${first} and`, condition, table].filter(Boolean).join(' ');
};

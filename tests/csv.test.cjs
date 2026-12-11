const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const ts = require('typescript');

// Load src/lib/csv.ts directly; it has no runtime imports.
function loadCsv() {
  const filename = path.join(__dirname, '..', 'src', 'lib', 'csv.ts');
  const source = ts.transpileModule(fs.readFileSync(filename, 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020 },
    fileName: filename,
  }).outputText;
  const module = { exports: {} };
  vm.runInNewContext(source, { module, exports: module.exports, String });
  return module.exports;
}

const { escapeCsv, toCsv, neutralizeFormula } = loadCsv();

test('text that would start a spreadsheet formula is prefixed', () => {
  for (const text of ['=1+1', '+SUM(A1)', '-2+3', '@cmd', '\tx']) {
    assert.equal(neutralizeFormula(text), `'${text}`);
  }
});

test('ordinary text is left alone', () => {
  for (const text of ['HEK293', 'a=b', '', '2026-01-01T00:00:00Z']) {
    assert.equal(neutralizeFormula(text), text);
  }
});

test('numbers stay numeric, including negatives', () => {
  assert.equal(escapeCsv(-4.5), '-4.5');
  assert.equal(escapeCsv(12), '12');
});

test('null and undefined become empty cells', () => {
  assert.equal(escapeCsv(null), '');
  assert.equal(escapeCsv(undefined), '');
});

test('quoting still applies after neutralising', () => {
  assert.equal(escapeCsv('=A,"B"'), '"\'=A,""B"""');
  assert.equal(escapeCsv('line1\nline2'), '"line1\nline2"');
});

test('toCsv neutralises every text cell of a row', () => {
  const out = toCsv(['name', 'value'], [['=HYPERLINK("x")', -1], ['@x', 2]]);
  const lines = out.trimEnd().split('\n');
  assert.equal(lines[0], 'name,value');
  assert.equal(lines[1], '"\'=HYPERLINK(""x"")",-1');
  assert.equal(lines[2], "'@x,2");
});

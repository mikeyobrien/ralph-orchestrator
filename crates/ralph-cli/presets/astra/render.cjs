// Shipped through stdin by "ralph hats evidence". Only the template is trusted.
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const {createHash} = require('node:crypto');
const dir = path.resolve(process.argv[2]);
const checking = process.argv[3] === '--check';
if (checking) writeArtifact('checks.json', JSON.stringify({status:'PENDING'})+'\n');
const input = JSON.parse(record('packet.json'));
const output = path.join(dir, 'index.html');
const esc = value => String(value).replaceAll('&', '&amp;').replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;').replaceAll('"', '&quot;').replaceAll("'", '&#39;');
function required(value, field) {
    assert(typeof value === 'string' && value.trim(), 'Missing ' + field);
    return esc(value);
}
function count(value) {
    assert(Number.isSafeInteger(value) && value >= 0, 'Expected a non-negative count');
    return value;
}
function record(name) {
    assert(/^[\w.-]+$/.test(name) && typeof name === 'string', 'Use a local evidence filename');
    const file = path.join(dir, name);
    assert(fs.lstatSync(file).isFile(), 'Expected regular file: ' + name);
    const text = fs.readFileSync(file, 'utf8').trim();
    assert(text, 'Empty record: ' + name);
    return text;
}
function proof(label, file) {
    return '<details class="proof"><summary>' + esc(label) + '</summary><pre>' +
        esc(record(file)) + '</pre></details>';
}
function section(label, body) {
    return '<details><summary>' + esc(label) + '</summary><div class=body>' + body + '</div></details>';
}
function criterion(c, i, all) {
    const pass = c.status === 'PASS';
    assert(['PASS','FAIL','PENDING','BLOCKED'].includes(c.status), 'Invalid criterion status');
    // The row already prints a stable AC number. Ignore a matching agent prefix.
    const prefix = new RegExp('^AC0*' + (i + 1) + '(?:[ :.–—-]+)', 'i');
    const title = required(c.title, 'criterion title').replace(prefix, '');
    const fields = ['task','command','expected','observed','exit'];
    const logs = c.logs ?? [];
    assert(Array.isArray(logs), 'logs must be a list');
    if (pass) {
        for (const key of fields.slice(0,4)) required(c[key], key);
        assert(Number.isInteger(c.exit) || (typeof c.exit === 'string' && c.exit.trim()), 'Missing exit');
        assert(logs.length, 'Passing checks require log evidence');
    }
    const rows = fields.map(k => '<dt>' + k[0].toUpperCase() + k.slice(1) +
        '</dt><dd>' + esc(c[k] ?? 'Pending') + '</dd>').join('');
    const label = pass ? '<i class=check>✓</i>Pass' : c.status;
    return `<details ${i === 0 ? 'open' : ''} ${i === all.length-1 ? 'class=last' : ''}>
<summary><span class=ac>AC${String(i+1).padStart(2,'0')}</span><span class=criterion-title>${title}</span><span class="badge ${c.status.toLowerCase()}">${label}</span></summary>
<div class=body><p>${required(c.summary,'summary')}</p><details class=proof><summary>View test output</summary>
<dl>${rows}</dl>${logs.map(f => '<b>' + esc(f) + '</b><pre>' + esc(record(f)) + '</pre>').join('')}</details></div></details>`;
}
function render(data) {
    const {criteria, stages, risks, files, tests, openTasks} = data;
    for (const list of [criteria, stages, risks]) assert(Array.isArray(list) && list.length, 'Supply criteria, stages and risks');
    assert(Array.isArray(files) && new Set(files).size === files.length, 'Expected unique files');
    assert(count(tests.passed) <= count(tests.total), 'Invalid test counts');
    count(openTasks);
    assert(typeof data.signed === 'boolean' && typeof data.finalized === 'boolean',
        'Set signed and finalized to true or false');
    const rows = criteria.map(criterion).join('');
    const passed = criteria.filter(c => c.status === 'PASS').length;
    const state = ['FAIL','BLOCKED','PENDING'].find(s => criteria.some(c => c.status === s))
        ?? (tests.passed < tests.total ? 'FAIL' : openTasks || !data.signed ? 'PENDING' : 'PASS');
    const ok = state === 'PASS';
    assert(!data.finalized || ok, 'Cannot finalize incomplete evidence');
    assert(!data.signed || (data.signed === true && ok && files.length), 'Cannot sign incomplete evidence');
    const decision = ok ? 'Independent QA signed off · ' + (data.finalized === true ? 'Finalized by Astra' : 'Awaiting Astra')
        : state + ' · ' + required(data.reason, 'reason for incomplete review');
    const hashes = files.map(file => {
        required(file,'delivery path');
        assert(!path.isAbsolute(file) && !file.split(/[\\/]/).includes('..'), 'Use project-relative paths');
        const real = fs.realpathSync(file);
        assert(real.startsWith(fs.realpathSync('.') + path.sep) && fs.lstatSync(file).isFile(), 'Expected local delivery file');
        return createHash('sha256').update(fs.readFileSync(real)).digest('hex') + '  ' + file;
    });
    if (ok) {
        assert.match(record('signoff.md'), /\bPASS\b/, 'Missing PASS signoff');
        assert.deepEqual(record('delivery.sha256').split(/\r?\n/).sort(), [...hashes].sort(), 'Delivery changed since QA');
    }
    const metrics = [[passed+'/'+criteria.length,'Criteria passed'],[tests.passed+'/'+tests.total,'Tests passed'],
        [ok ? files.length+'/'+files.length : '—','Files verified'],[openTasks,'Open tasks']];
    const columns = stages.map((_, index) => {
        const weight = data.stageSeconds?.[index] ?? 1;
        assert(Number.isFinite(weight) && weight > 0, 'Invalid stage duration');
        // Leave enough room for the final stage label on short iterations.
        const min = index === stages.length-1 ? '72px' : '0';
        return 'minmax(' + min + ',' + weight + 'fr)';
    }).join(' ');
    const timeline = stages.map(s => '<span>' + required(s,'stage') + '</span>').join('');
    const manifest = hashes.map((line,i) => '<div class=sheet><b>' + esc(files[i]) + '</b><code>' + line.slice(0,64) + '</code></div>').join('');
    const records = proof('Original QA report','report.md') + (ok ? proof('QA signoff','signoff.md') : '') +
        (data.finalized === true ? proof('Astra finalization','finalization.md') : '');
    const content = '<div class=metrics>' + metrics.map(([v,k]) => '<div><span class=num>'+v+'</span>'+k+'</div>').join('') +
        '</div><div class=timeline style="--columns:'+columns+'">'+timeline+'</div><h2>Acceptance criteria</h2>' + rows +
        '<h2>Review record</h2><p class=note>' + required(data.scope,'scope') + '</p>' +
        section('Delivery manifest · '+files.length+' files',manifest + (ok ? proof('SHA-256 manifest','delivery.sha256') : '')) +
        section('QA signoff and final decision','<p>'+decision+'</p>'+records) +
        section('Model routing and handoffs',proof('Run record','routing.log')) +
        section('Limitations','<ol>'+risks.map(r => '<li>'+required(r,'risk')+'</li>').join('')+'</ol>');
    const values = {title:required(data.title,'title'),meta:required(data.meta,'date and revision'),
        state:state.toLowerCase(),decision,content,date:esc(data.meta)};
    return template.replace(/\{\{(\w+)\}\}/g, (_,key) => values[key]);
}
function writeArtifact(name, content) {
    const temp = fs.mkdtempSync(path.join(dir,'.packet-'));
    try {
        const staged = path.join(temp,'file');
        fs.writeFileSync(staged,content);
        fs.renameSync(staged,path.join(dir,name));
    } finally {
        fs.rmSync(temp,{recursive:true,force:true});
    }
}
const html = render(input);
writeArtifact('index.html',html);
console.log('Rendered',output);

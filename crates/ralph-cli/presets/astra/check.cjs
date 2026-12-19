
// Run only against the freshly rendered, self-contained page.
async function checkPdf(pdfjs, bytes, format) {
    const doc = await pdfjs.getDocument({data:new Uint8Array(bytes),useSystemFonts:true}).promise;
    try {
        let text = '';
        for (let i=1;i<=doc.numPages;i++) {
            const page = await doc.getPage(i);
            const {items} = await page.getTextContent();
            const body = items.map(item => item.str).join('').replace(/\s/g,'');
            assert(body.includes('EVIDENCEPACKET'), format+' missing print footer on page '+i);
            assert(body.length > 35, format+' nearly empty page '+i);
            if (i === 1) {
                assert(body.includes('AC01'), format+' missing summary');
                if (input.criteria.length <= 6) assert(body.includes('AC0'+input.criteria.length), format+' summary exceeds page one');
            }
            text += body;
        }
        for (const label of ['Reviewrecord','Verificationmethods','Supportingrecords']) {
            assert(text.includes(label),format+' missing '+label);
        }
        // Headings can change when the print appendix merges identical logs.
        const records = ['report.md', 'routing.log'];
        if (input.signed) records.push('signoff.md');
        if (input.finalized) records.push('finalization.md');
        for (const file of records) {
            const sample = record(file).replace(/\s/g,'').slice(0,32);
            assert(text.includes(sample), format+' missing content from '+file);
        }
        console.log(format, doc.numPages, 'pages');
    } finally { await doc.destroy(); }
}
async function checkPage(page,width) {
    const mobile = width < 500;
    page.setDefaultTimeout(5000);
    const errors = [];
    page.on('pageerror',e => errors.push(e.message));
    page.on('console',m => { if (['error','warning'].includes(m.type())) errors.push(m.text()); });
    await page.route('**/*', route => route.abort());
    await page.setContent(html);
    assert.equal(await page.locator('h1').textContent(),input.title);
    const groups = page.locator('details');
    const opened = () => page.locator('details[open]').count();
    assert.equal(await opened(),1);
    assert.equal(await page.locator('.seal').isVisible(),input.signed === true);
    const shot = async name => writeArtifact(name+'.png',await page.screenshot());
    if (width===1440 || width===390) await shot(mobile?'Mobile':'Desktop');
    const row = page.locator('main>details').first();
    const top = row.locator('summary').first();
    const toggle = locator => mobile ? locator.tap() : locator.press('Enter');
    await toggle(top);
    assert.equal(await opened(),0);
    await toggle(top);
    const nested = row.locator('.proof summary');
    await toggle(nested);
    assert(await row.locator('dl').isVisible());
    if (input.criteria[0].logs?.length) assert(await row.locator('pre').first().isVisible());
    if (width===390) {
        await nested.evaluate(el => el.scrollIntoView());
        await shot('Proof');
    }
    await nested.press('Space');
    assert.equal(await opened(),1);
    await page.getByText('Expand all',{exact:true}).click();
    assert.equal(await opened(),await groups.count());
    assert.equal(await page.locator('pre:visible').count(),await page.locator('pre').count());
    const overflow = await page.evaluate(() =>
        document.documentElement.scrollWidth > innerWidth ||
        [...document.querySelectorAll('summary,pre,.body,.intro,.timeline')].some(el => el.scrollWidth>el.clientWidth+2));
    assert(!overflow,'Horizontal overflow at '+width);
    await page.getByText('Collapse all',{exact:true}).click();
    assert.equal(await opened(),0);
    await toggle(top);
    if (width===1440) {
        const {pathToFileURL} = require('node:url');
        const pdfjs = await import(pathToFileURL(require.resolve('pdfjs-dist/legacy/build/pdf.mjs')).href);
        for (const format of ['A4','Letter']) {
            const bytes = await page.pdf({format,printBackground:true});
            writeArtifact(format+'.pdf',bytes);
            await checkPdf(pdfjs,bytes,format);
            assert.equal(await opened(),1);
            assert(await row.locator('.proof summary').isVisible());
            assert.equal(await page.locator('.appendix').count(),0);
        }
        await page.evaluate(() => {window.print=()=>{window.printClicked=true;};});
        await page.locator('#print').click();
        assert(await page.evaluate(()=>window.printClicked));
    }
    assert.deepEqual(errors,[]);
    console.log(width,'px PASS');
}
async function check() {
    const {chromium} = require('playwright');
    const browser = await chromium.launch({channel:process.env.RALPH_CHROME_CHANNEL || undefined});
    try {
        for (const width of [1440,390,320,768,430]) {
            const page = await browser.newPage({viewport:{width,height:width<500?844:1050},isMobile:width<500,hasTouch:width<500});
            await checkPage(page,width);
            await page.close();
        }
    } finally { await browser.close(); }
    writeArtifact('checks.json', JSON.stringify({
        sha256:createHash('sha256').update(html).digest('hex'),
        widths:[1440,390,320,768,430],print:['A4','Letter'],status:'PASS'
    },null,2)+'\n');
}
if (checking) {
    check().catch(error => {
        writeArtifact('checks.json', JSON.stringify({status:'FAIL'})+'\n');
        console.error(error);
        process.exitCode = 1;
    });
}

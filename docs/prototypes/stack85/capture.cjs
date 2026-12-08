// Drives the actual Electron window. No DOM state injection or mocked renderer.
const {_electron} = require('playwright-core');
const fs = require('node:fs');
const path = require('node:path');
(async () => {
  const backend = process.env.STACK85_BACKEND;
  const app = await _electron.launch({executablePath:require('electron'), args:[__dirname, '--ozone-platform='+backend, '--force-renderer-accessibility'], env:process.env, timeout:15000});
  app.process().stderr.on('data', data => process.stderr.write(data));
  try {
    const page = await app.firstWindow();
    await page.getByText('Public daemon status loaded.',{exact:false}).waitFor();
    await page.getByRole('button',{name:'bob@example.test'}).click();
    await page.getByText('System appearance: Dark. System accent mapped to Blue.',{exact:true}).waitFor();
    const pause = page.getByRole('button',{name:'Pause background work',exact:true});
    await pause.focus(); await page.keyboard.press('Enter');
    await page.getByRole('button',{name:'Resume background work',exact:true}).waitFor();
    await page.screenshot({path:path.join(process.env.STACK85_ROOT,backend+'-dark.png')});
    fs.writeFileSync(path.join(process.env.STACK85_ROOT,backend+'-paused'),'ready');
    // External observer verifies public daemon state and then changes portal input.
    await page.getByText('System appearance: Light. System accent mapped to Rose.',{exact:true}).waitFor({timeout:15000});
    if (!await page.getByRole('button',{name:'Resume background work',exact:true}).evaluate(el=>el===document.activeElement)) throw Error('Portal update stole focus');
    await page.getByLabel('Appearance',{exact:true}).selectOption('dark');
    fs.writeFileSync(path.join(process.env.STACK85_ROOT,backend+'-mixed-appearance'),'ready');
    await page.getByText('Manual appearance: dark. System accent mapped to Green.',{exact:true}).waitFor();
    await page.getByLabel('Accent',{exact:true}).selectOption('Teal');
    await page.getByLabel('Appearance',{exact:true}).selectOption('system');
    fs.writeFileSync(path.join(process.env.STACK85_ROOT,backend+'-mixed-accent'),'ready');
    await page.getByText('System appearance: Dark. Manual accent: Teal.',{exact:true}).waitFor();
    await page.getByLabel('Appearance',{exact:true}).selectOption('light');
    await page.getByText('Manual appearance: light. Manual accent: Teal.',{exact:true}).waitFor();
    fs.writeFileSync(path.join(process.env.STACK85_ROOT,backend+'-manual'),'ready');
    // Tab through real controls; preferences remain native select controls.
    await page.getByLabel('Accent',{exact:true}).focus(); await page.keyboard.press('Tab');
    await page.screenshot({path:path.join(process.env.STACK85_ROOT,backend+'-manual.png')});
    await page.getByLabel('Appearance',{exact:true}).selectOption('system');
    await page.getByLabel('Accent',{exact:true}).selectOption('system');
    await page.getByText('System appearance unavailable; using Light — app fallback. System accent unavailable; using Indigo — app default.',{exact:true}).waitFor({timeout:15000});
    await page.setViewportSize({width:360,height:640});
    if (!await page.evaluate(()=>document.documentElement.scrollWidth <= innerWidth)) throw Error('Narrow view overflows');
    await page.screenshot({path:path.join(process.env.STACK85_ROOT,backend+'-fallback-narrow.png'),fullPage:true});
    console.log('PASS '+backend+': keyboard pause, portal live input, focus retention, independent manual preferences, unavailable fallback, narrow rendering');
  } finally { await app.close(); }
})().catch(error=>{console.error(error);process.exitCode=1;});

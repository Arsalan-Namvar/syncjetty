'use strict';
const $ = id => document.getElementById(id);
let snapshot, selected, desktop = {}, busy = false;
const palette = {Indigo:['#4F46A5','#C6BFFF'],Blue:['#185B9D','#A0CAFF'],Teal:['#006B60','#82D5C6'],Green:['#38683D','#A0D4A0'],Rose:['#984167','#FFB0D1'],Amber:['#7C5700','#F4C459']};
function preferences() {
  const scheme = desktop['color-scheme'];
  const appearance = $('appearance').value;
  const dark = appearance === 'dark' || (appearance === 'system' && scheme === 1);
  const rgb = desktop['accent-color'];
  let accent = $('accent').value;
  let message = appearance === 'system' ? ([1,2].includes(scheme) ? `System appearance: ${dark ? 'Dark' : 'Light'}.` : 'System appearance unavailable; using Light — app fallback.') : `Manual appearance: ${appearance}.`;
  if (accent === 'system') {
    if (Array.isArray(rgb) && rgb.length === 3 && rgb.every(v => Number.isFinite(v) && v >= 0 && v <= 1)) {
      // Tracer mapping: nearest light control RGB. Production must validate perceptual mapping.
      accent = Object.keys(palette).reduce((best, name) => {
        const distance = key => palette[key][0].slice(1).match(/../g).reduce((sum, hex, i) => sum + (parseInt(hex,16)/255-rgb[i])**2, 0);
        return distance(name) < distance(best) ? name : best;
      }, 'Indigo');
      message += ` System accent mapped to ${accent}.`;
    } else { accent = 'Indigo'; message += ' System accent unavailable; using Indigo — app default.'; }
  } else message += ` Manual accent: ${accent}.`;
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
  document.documentElement.style.setProperty('--accent', palette[accent][dark ? 1 : 0]);
  $('desktop').textContent = message;
}
function render() {
  const account = snapshot.accounts.find(a => a.identity.id === selected);
  for (const button of $('accounts').children) button.setAttribute('aria-pressed', String(button.dataset.id === selected));
  $('raw').textContent = JSON.stringify(snapshot.accounts.map(a => ({id:a.identity.id,paused:a.paused,work_offline:a.work_offline,mount:a.mount,needs_reconnect:a.needs_reconnect,activated:a.activated})),null,2);
  if (!account) return;
  $('identity').textContent = account.identity.email;
  $('health').replaceChildren();
  for (const label of [account.paused?'Background paused':'Background running',account.work_offline?'Work offline on':'Online permitted',`Mount: ${JSON.stringify(account.mount)}`,account.needs_reconnect?'Reconnect required':'Authenticated',account.activated?'Activated':'Not activated',`Pending uploads: ${account.uploads.filter(u => u.state !== 'Uploaded').length}`,`Conflicts: ${account.conflicts.length}`,`Last metadata check: ${account.last_successful_check ? new Date(account.last_successful_check*1000).toISOString() : 'unavailable'}`]) {
    const chip = document.createElement('span'); chip.textContent=label; $('health').append(chip);
  }
  $('pause').disabled = false;
  $('pause').setAttribute('aria-disabled', String(busy));
  $('pause').textContent = account.paused ? 'Resume background work' : 'Pause background work';
}
async function refresh() {
  snapshot = await window.tracer.status();
  if (!selected) selected = snapshot.accounts[0]?.identity.id;
  $('accounts').replaceChildren();
  for (const account of snapshot.accounts) {
    const button = document.createElement('button'); button.textContent=account.identity.email; button.dataset.id=account.identity.id;
    button.onclick=() => { selected=account.identity.id; render(); $('workspace').focus(); };
    $('accounts').append(button);
  }
  render(); $('status').textContent = snapshot.accounts.length ? 'Public daemon status loaded. Metadata checks are not cloud-completion evidence.' : 'No accounts connected.';
}
$('pause').onclick = async () => {
  if (busy) return;
  busy=true; render();
  try { const account=snapshot.accounts.find(a=>a.identity.id===selected); snapshot=await window.tracer.pause(selected,!account.paused); render(); $('status').textContent='Daemon acknowledged targeted background setting. Work offline unchanged.'; }
  catch(error) { $('status').textContent=`Action failed: ${error.message}`; }
  finally { busy=false; render(); }
};
$('appearance').onchange=preferences; $('accent').onchange=preferences;
window.tracer.onDesktop(value=> { desktop=value; preferences(); });
window.tracer.desktop().then(value=> { desktop=value; preferences(); });
refresh().catch(error=> { $('status').textContent=`Daemon unavailable: ${error.message}`; });

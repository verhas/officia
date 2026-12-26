/* How the results of workflow tests look: green passed, red failed, yellow
   skipped, to do or broken. Used by the test editor and the report page
   (web/tests/). The server's side is src/script_test.rs. */
(()=>{
const esc=v=>String(v??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const css=`
:root{--t-pass:light-dark(#0b6b3a,#6fdc9f);--t-pass-bg:light-dark(#e3f5ea,#0f2e1f);--t-fail:light-dark(#b3261e,#ff8a80);--t-fail-bg:light-dark(#fde4e1,#3a1513);--t-warn:light-dark(#7a5200,#ffd166);--t-warn-bg:light-dark(#fff3cf,#352a0b);--t-warn-mark:light-dark(#e0a400,#ffd166)}
.tsum{display:flex;flex-wrap:wrap;gap:6px;margin:0 0 10px}
.tsum span{border-radius:99px;padding:2px 10px;font-size:13.5px;font-weight:600}
.tsum .pass{background:var(--t-pass-bg);color:var(--t-pass)}.tsum .fail{background:var(--t-fail-bg);color:var(--t-fail)}.tsum .warn{background:var(--t-warn-bg);color:var(--t-warn)}
.tbar{display:flex;height:8px;border-radius:4px;overflow:hidden;margin:0 0 12px;background:var(--line)}
.tbar i{display:block}.tbar .pass{background:var(--t-pass)}.tbar .fail{background:var(--t-fail)}.tbar .warn{background:var(--t-warn-mark)}
.tcases{list-style:none;margin:0;padding:0}
.tcase{display:grid;grid-template-columns:auto minmax(0,1fr) auto;gap:2px 8px;align-items:start;padding:6px 8px;border-radius:7px;border-left:4px solid transparent;margin:0 0 4px}
.tcase.pass{border-color:var(--t-pass)}.tcase.fail{border-color:var(--t-fail);background:var(--t-fail-bg)}.tcase.warn{border-color:var(--t-warn-mark);background:var(--t-warn-bg)}
.tcase .dot{font-size:13px;line-height:1.45}
.tcase.pass .dot{color:var(--t-pass)}.tcase.fail .dot{color:var(--t-fail)}.tcase.warn .dot{color:var(--t-warn)}
.tcase .doc{overflow-wrap:anywhere}
.tcase .nm{font:12.5px "Red Hat Mono",monospace;color:var(--muted);display:block}
.tcase .msg{grid-column:2/4;font-size:13.5px;overflow-wrap:anywhere}
.tcase .ln{border:0;background:none;padding:0;color:var(--mag);cursor:pointer;font:inherit;font-weight:600}
.tcase .again{border:1px solid var(--line);background:transparent;color:inherit;border-radius:6px;padding:0 7px;cursor:pointer;font-size:12.5px;min-height:24px}
.tcase .again:hover{border-color:var(--mag)}
.tprob{border-left:4px solid var(--t-warn-mark);background:var(--t-warn-bg);padding:6px 10px;border-radius:7px;margin:0 0 8px;overflow-wrap:anywhere}`;
const KIND={passed:'pass',failed:'fail',skipped:'warn',todo:'warn',broken:'warn'};
const WORD={passed:'Passed',failed:'Failed',skipped:'Skipped',todo:'To do',broken:'Broken'};
const DOT={passed:'●',failed:'✖',skipped:'▲',todo:'▲',broken:'▲'};
/* Counts of cases by colour; a test that could not run counts as one broken. */
function count(outcomes){
  const n={passed:0,failed:0,skipped:0,todo:0,broken:0};
  for(const o of outcomes){if(o.problem)n.broken++;for(const c of o.cases||[])n[c.status]++}
  return n;
}
function colour(o){const n=count([o]);return n.failed?'fail':n.broken||n.skipped||n.todo?'warn':n.passed?'pass':'warn'}
function summary(outcomes){
  const n=count(outcomes),all=Object.values(n).reduce((a,b)=>a+b,0);
  const part=(k,cls)=>n[k]?`<span class="${cls}">${n[k]} ${WORD[k].toLowerCase()}</span>`:'';
  const bar=all?`<div class="tbar" role="img" aria-label="${n.passed} passed, ${n.failed} failed, ${n.skipped+n.todo+n.broken} not judged">${['passed','failed','skipped','todo','broken'].filter(k=>n[k]).map(k=>`<i class="${KIND[k]}" style="width:${100*n[k]/all}%"></i>`).join('')}</div>`:'';
  return `<div class="tsum">${part('passed','pass')}${part('failed','fail')}${part('todo','warn')}${part('skipped','warn')}${part('broken','warn')}${all?'':'<span class="warn">no tests</span>'}</div>${bar}`;
}
/* One test object's cases. opts.again: offer ▶ per case; opts.lines: line numbers are buttons. */
function cases(o,opts={}){
  const prob=o.problem?`<p class="tprob"><b>Could not run${o.line?` (line ${opts.lines?`<button class="ln" data-line="${o.line}">${o.line}</button>`:o.line})`:''}:</b> ${esc(o.problem)}</p>`:'';
  return prob+`<ol class="tcases">${(o.cases||[]).map(c=>{
    const k=KIND[c.status],ln=c.line?(opts.lines?` · <button class="ln" data-line="${c.line}">line ${c.line}</button>`:` · line ${c.line}`):'';
    return `<li class="tcase ${k}"><span class="dot" aria-hidden="true">${DOT[c.status]}</span><span class="doc">${esc(c.doc||c.name)}<span class="nm">${esc(c.name)} · ${WORD[c.status]}</span></span>${opts.again?`<button class="again" data-only="${esc(c.name)}" title="Run only this test">▶</button>`:'<span></span>'}${c.message?`<span class="msg">${esc(c.message)}${ln}</span>`:''}</li>`}).join('')}</ol>`;
}
const st=document.createElement('style');st.textContent=css;document.head.appendChild(st);
window.TestReport={summary,cases,colour,count,esc};
})();

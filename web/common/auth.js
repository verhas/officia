/* Login: a request the server refuses with 401 means the session has ended
   (or never began), so the page goes to the login page, which comes back
   here afterwards. Logging in and out themselves are left alone. A 403 that
   says two-factor authentication must be set up first goes to the account
   page.

   It also applies the settings every page shares (/api/settings/ui): the
   colours, the company's name, the messages showing now, and the time zone
   and date format, through officiaWhen(). The last known values apply at
   once (localStorage), the server's as soon as they arrive. officiaUi
   resolves to them all. */
(()=>{
  const plain=window.fetch.bind(window);
  const own=u=>{try{const p=new URL(String(u instanceof Request?u.url:u),location.href);return p.origin===location.origin&&p.pathname.startsWith('/api/')&&!/^\/api\/(login|logout|session)\b/.test(p.pathname)}catch(e){return false}};
  window.fetch=async(...args)=>{
    const r=await plain(...args);
    if(r.status===401&&own(args[0])&&!location.pathname.startsWith('/login/'))
      location.assign('/login/?next='+encodeURIComponent(location.pathname+location.search+location.hash));
    else if(r.status===403&&r.headers.get('x-officia-need-2fa')&&!location.pathname.startsWith('/account/'))
      location.assign('/account/?need2fa=1');
    return r;
  };

  let P={};try{P=JSON.parse(localStorage.getItem('officia.ui')||'{}')||{}}catch(e){}
  window.officiaPrefs=()=>P;

  const theme=t=>{const e=document.documentElement;e.style.colorScheme=t==='light'||t==='dark'?t:'';e.dataset.theme=t||'auto'};
  theme(P.theme||localStorage.getItem('officia.theme'));
  window.officiaApplyTheme=theme;

  /* A moment as the user's settings write it. */
  const zone=()=>{const z=P.time_zone;if(!z)return undefined;try{new Intl.DateTimeFormat('en',{timeZone:z});return z}catch(e){return undefined}};
  window.officiaZone=zone;
  window.officiaWhen=(s,dateOnly)=>{
    const d=s instanceof Date?s:new Date(s);if(isNaN(d))return'';
    const tz=zone(),f=P.date_format||'browser';
    if(f==='browser')return d.toLocaleString(undefined,dateOnly?{year:'numeric',month:'short',day:'numeric',timeZone:tz}:{year:'numeric',month:'short',day:'numeric',hour:'2-digit',minute:'2-digit',timeZone:tz});
    const p=Object.fromEntries(new Intl.DateTimeFormat('en-GB',{timeZone:tz,year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hourCycle:'h23'}).formatToParts(d).map(x=>[x.type,x.value]));
    const h=+p.hour,t=f==='american'?`${h%12||12}:${p.minute} ${h<12?'AM':'PM'}`:`${p.hour}:${p.minute}`;
    const day={iso:`${p.year}-${p.month}-${p.day}`,european:`${p.day}.${p.month}.${p.year}`,british:`${p.day}/${p.month}/${p.year}`,american:`${p.month}/${p.day}/${p.year}`}[f]||`${p.year}-${p.month}-${p.day}`;
    return dateOnly?day:`${day} ${t}`;
  };

  /* The company's name instead of Officia, in the tab and the top bar. */
  const company=()=>{
    const n=(P.company||'').trim();if(!n)return;
    if(/Officia$/.test(document.title))document.title=document.title.replace(/Officia$/,n);
    for(const a of document.querySelectorAll('header a, .top a'))if(a.textContent.trim()==='Officia'&&!a.classList.contains('btn')){a.textContent=n;a.title='Officia'}
  };

  /* Messages showing now, each closable for this browser. */
  const closed=()=>{try{return JSON.parse(localStorage.getItem('officia.closed')||'[]')}catch(e){return[]}};
  const key=m=>m.start+'|'+m.text;
  function messages(){
    document.querySelector('#omsgs')?.remove();
    const shut=closed(),L=(P.messages||[]).filter(m=>!shut.includes(key(m)));
    if(!L.length||!document.body)return;
    if(!document.querySelector('#omsgcss')){const st=document.createElement('style');st.id='omsgcss';st.textContent='#omsgs{display:grid;gap:4px;padding:6px max(16px,2vw) 0}#omsgs div{display:flex;gap:12px;align-items:flex-start;background:light-dark(#fff4d6,#3a3214);color:light-dark(#4a3700,#ffe6a3);border:1px solid light-dark(#e8c96a,#6b5a20);border-radius:8px;padding:7px 12px;font-size:14px}#omsgs p{margin:0;flex:1;white-space:pre-wrap}#omsgs button{all:unset;cursor:pointer;padding:0 4px;font-weight:700}';document.head.append(st)}
    const box=document.createElement('div');box.id='omsgs';box.setAttribute('role','status');
    for(const m of L){const d=document.createElement('div'),p=document.createElement('p'),b=document.createElement('button');
      p.textContent=m.text;b.textContent='✕';b.title='Close this message';b.setAttribute('aria-label','Close this message');
      b.addEventListener('click',()=>{localStorage.setItem('officia.closed',JSON.stringify([...closed(),key(m)].slice(-100)));d.remove();if(!box.children.length)box.remove()});
      d.append(p,b);box.append(d)}
    const top=document.querySelector('body > header');top?top.after(box):document.body.prepend(box);
  }
  const apply=()=>{theme(P.theme);company();messages()};
  if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',apply);else apply();

  window.officiaLoadUi=()=>{
    const h={},u=localStorage.getItem('officia.user');if(u)h['x-officia-user']=u;
    return plain('/api/settings/ui',{headers:h}).then(r=>r.ok?r.json():null).then(v=>{
      if(!v)return P;
      P=v;localStorage.setItem('officia.ui',JSON.stringify(v));localStorage.setItem('officia.theme',v.theme||'auto');
      if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',apply);else apply();
      return v}).catch(()=>P);
  };
  window.officiaUi=location.pathname.startsWith('/login/')?Promise.resolve(P):window.officiaLoadUi();
  window.officiaLogout=async()=>{
    await plain('/api/logout',{method:'POST'}).catch(()=>{});
    localStorage.removeItem('officia.user');localStorage.removeItem('officia.god');
    location.assign('/login/');
  };
})();

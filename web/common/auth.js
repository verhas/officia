/* Login: a request the server refuses with 401 means the session has ended
   (or never began), so the page goes to the login page, which comes back
   here afterwards. Logging in and out themselves are left alone. */
(()=>{
  const plain=window.fetch.bind(window);
  const own=u=>{try{const p=new URL(String(u instanceof Request?u.url:u),location.href);return p.origin===location.origin&&p.pathname.startsWith('/api/')&&!/^\/api\/(login|logout|session)\b/.test(p.pathname)}catch(e){return false}};
  window.fetch=async(...args)=>{
    const r=await plain(...args);
    if(r.status===401&&own(args[0])&&!location.pathname.startsWith('/login/'))
      location.assign('/login/?next='+encodeURIComponent(location.pathname+location.search+location.hash));
    return r;
  };
  window.officiaLogout=async()=>{
    await plain('/api/logout',{method:'POST'}).catch(()=>{});
    localStorage.removeItem('officia.user');localStorage.removeItem('officia.god');
    location.assign('/login/');
  };
})();

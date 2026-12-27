package server

// landingHTML is served at GET /r/{roomID}. It intentionally knows nothing
// about the room: the invite secret lives in the URL fragment, which browsers
// never send to the server, so a shared link opened without the app gives
// attackers no signal that the room exists.
const landingHTML = `<!doctype html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex, nofollow">
<title>SoundLink — комната</title>
<style>
  body{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;
       background:#000;color:rgba(255,255,255,.92);font:15px/1.5 -apple-system,'Segoe UI',Roboto,sans-serif;text-align:center}
  .card{max-width:420px;padding:36px 28px;border-radius:24px;background:rgba(255,255,255,.06);
        border:1px solid rgba(255,255,255,.12)}
  h1{font-size:20px;margin:0 0 10px}
  p{color:rgba(255,255,255,.6);margin:0 0 20px}
  a.btn{display:inline-block;padding:10px 22px;border-radius:999px;background:#7C5CFF;color:#fff;
        text-decoration:none;font-weight:600}
  code{background:rgba(255,255,255,.08);padding:2px 6px;border-radius:6px}
</style>
</head>
<body>
  <div class="card">
    <h1>Комната SoundLink</h1>
    <p>Откройте ссылку-приглашение в приложении <b>SoundLink</b> для macOS —
    вставьте её в верхнее поле или используйте «ROOM'S&nbsp;→&nbsp;+</b>&nbsp;→&nbsp;«Подключиться».</p>
    <a class="btn" href="#" id="open">Открыть в приложении</a>
    <p style="margin-top:18px;font-size:12px">Если приложение не установлено — скачайте
    <code>SoundLink.app</code> и вставьте полную ссылку из адресной строки.</p>
  </div>
<script>
  // Rebuild the deep link from the fragment so the invite secret is handled only
  // on the client; the server never saw it.
  var btn = document.getElementById('open');
  btn.href = 'soundlink://join?server=' + encodeURIComponent(location.origin) +
             '&path=' + encodeURIComponent(location.pathname) +
             '&token=' + encodeURIComponent(location.hash.replace(/^#/, ''));
</script>
</body>
</html>
`

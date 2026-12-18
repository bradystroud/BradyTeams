(function () {
  var root = document.documentElement;
  var media = window.matchMedia("(prefers-color-scheme: dark)");
  var reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  // data-theme holds an explicit choice; data-dark mirrors the theme in effect.
  function isDark() {
    return root.dataset.theme ? root.dataset.theme === "dark" : media.matches;
  }
  var themeButton = document.getElementById("theme");
  function syncTheme() {
    var dark = isDark();
    root.toggleAttribute("data-dark", dark);
    if (themeButton) themeButton.setAttribute("aria-label", dark ? "Switch to light theme" : "Switch to dark theme");
  }
  syncTheme();
  media.addEventListener && media.addEventListener("change", syncTheme);
  if (themeButton) themeButton.addEventListener("click", function () {
    var next = isDark() ? "light" : "dark";
    root.dataset.theme = next;
    try { localStorage.setItem("theme", next); } catch (e) {}
    syncTheme();
  });

  // Point the download buttons at the visitor's platform.
  var ua = navigator.userAgent || "";
  var os = /Android|iPhone|iPad/.test(ua) ? null
    : /Windows/.test(ua) ? "windows"
    : /Mac OS X|Macintosh/.test(ua) ? "mac"
    : /Linux|X11/.test(ua) ? "linux" : null;
  var names = { windows: "Windows", mac: "macOS", linux: "Linux" };
  if (os) {
    var hero = document.getElementById("hero-download");
    if (hero) hero.textContent = "Download for " + names[os];
    var row = document.querySelector('.platforms [data-os="' + os + '"]');
    if (row) {
      row.classList.add("yours");
      row.parentNode.insertBefore(row, row.parentNode.firstChild);
    }
  }

  // Copy the build commands.
  var copy = document.getElementById("copy");
  if (copy && navigator.clipboard) copy.addEventListener("click", function () {
    var lines = Array.prototype.map.call(document.querySelectorAll("#build-cmd .l"), function (l) { return l.textContent; });
    navigator.clipboard.writeText(lines.join("\n")).then(function () {
      copy.textContent = "Copied";
      setTimeout(function () { copy.textContent = "Copy"; }, 1500);
    });
  });

  // Play the terminal session once, when it scrolls into view. Lines keep their
  // space while hidden, so the page does not shift as they appear.
  var term = document.getElementById("term");
  if (!term || reduce || !("IntersectionObserver" in window)) return;
  var lines = Array.prototype.slice.call(term.querySelectorAll(".l"));
  var texts = lines.map(function (l) { return l.innerHTML; });
  term.parentNode.classList.add("typing");
  lines.forEach(function (l) { l.classList.add("pending"); });

  function play() {
    var i = 0;
    function next() {
      if (i >= lines.length) {
        term.parentNode.classList.remove("typing");
        term.parentNode.classList.add("typed");
        return;
      }
      var line = lines[i], html = texts[i];
      line.classList.remove("pending");
      i++;
      if (line.classList.contains("c")) {
        var full = line.textContent, n = 0;
        line.textContent = "";
        (function type() {
          n++;
          line.textContent = full.slice(0, n);
          if (n < full.length) setTimeout(type, 22 + Math.random() * 40);
          else { line.innerHTML = html; setTimeout(next, 320); }
        })();
      } else {
        setTimeout(next, 70);
      }
    }
    setTimeout(next, 300);
  }

  var io = new IntersectionObserver(function (entries) {
    if (entries[0].isIntersecting) { io.disconnect(); play(); }
  }, { threshold: 0.35 });
  io.observe(term);
})();

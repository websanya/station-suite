(function () {
  // Soft redirect legacy ?lang=ru / ?lang=en links while keeping URL hash.
  try {
    var params = new URLSearchParams(window.location.search);
    var qLang = params.get("lang");
    var isRu = document.documentElement.lang === "ru";
    if (qLang === "ru" && !isRu) {
      window.location.replace("ru/" + window.location.hash);
      return;
    }
    if (qLang === "en" && isRu) {
      window.location.replace("../" + window.location.hash);
      return;
    }
  } catch (_) {}

  var meta = document.querySelector('meta[name="color-scheme"]');
  var tc = document.getElementById("meta-theme-color");
  var toggle = document.getElementById("theme-toggle");

  function systemDark() {
    return (
      window.matchMedia &&
      window.matchMedia("(prefers-color-scheme: dark)").matches
    );
  }

  function currentScheme() {
    try {
      var v = localStorage.getItem("color-scheme");
      return v === "light" || v === "dark" ? v : "light dark";
    } catch (_) {
      return "light dark";
    }
  }

  function isRenderedDark(scheme) {
    return scheme === "dark" || (scheme === "light dark" && systemDark());
  }

  function applyScheme(scheme) {
    if (meta) {
      meta.setAttribute("content", scheme);
    }
    var dark = isRenderedDark(scheme);
    if (tc) {
      tc.setAttribute("content", dark ? "#0d1016" : "#f8f9fb");
    }
    if (toggle) {
      var labelDark = toggle.getAttribute("data-label-dark") || "Dark";
      var labelLight = toggle.getAttribute("data-label-light") || "Light";
      toggle.textContent = dark ? labelLight : labelDark;
      toggle.setAttribute("aria-pressed", String(dark));
    }
  }

  applyScheme(currentScheme());

  if (toggle) {
    toggle.addEventListener("click", function () {
      var renderedDark = isRenderedDark(currentScheme());
      var target = renderedDark ? "light" : "dark";
      var sys = systemDark() ? "dark" : "light";
      var next = target === sys ? "light dark" : target;
      try {
        if (next === "light dark") {
          localStorage.removeItem("color-scheme");
        } else {
          localStorage.setItem("color-scheme", next);
        }
      } catch (_) {}
      applyScheme(next);
    });
  }

  window.addEventListener("storage", function (e) {
    if (e.key === "color-scheme") {
      applyScheme(currentScheme());
    }
  });

  var copyButtons = document.querySelectorAll(".copy-btn");
  for (var i = 0; i < copyButtons.length; i++) {
    (function (btn) {
      btn.addEventListener("click", function () {
        var block = btn.parentElement;
        var code = block ? block.querySelector("code") : null;
        if (!code || !navigator.clipboard) {
          return;
        }
        var doneText = btn.getAttribute("data-copied") || "Copied";
        var origText = btn.getAttribute("data-copy") || "Copy";
        navigator.clipboard.writeText(code.textContent || "").then(function () {
          btn.textContent = doneText;
          setTimeout(function () {
            btn.textContent = origText;
          }, 1500);
        });
      });
    })(copyButtons[i]);
  }
})();

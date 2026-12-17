(function () {
  try {
    var stored = localStorage.getItem("color-scheme");
    var scheme = stored === "light" || stored === "dark" ? stored : "light dark";
    var meta = document.querySelector('meta[name="color-scheme"]');
    if (meta) {
      meta.setAttribute("content", scheme);
    }
    var dark =
      scheme === "dark" ||
      (scheme === "light dark" &&
        window.matchMedia &&
        window.matchMedia("(prefers-color-scheme: dark)").matches);
    var tc = document.getElementById("meta-theme-color");
    if (tc) {
      tc.setAttribute("content", dark ? "#0d1016" : "#f8f9fb");
    }
  } catch (_) {
    // Ignore storage access errors in restricted contexts.
  }
})();

// Runs before first paint so a saved theme choice does not flash.
try { var t = localStorage.getItem("theme"); if (t === "light" || t === "dark") document.documentElement.dataset.theme = t; } catch (e) {}
document.documentElement.classList.add("js");

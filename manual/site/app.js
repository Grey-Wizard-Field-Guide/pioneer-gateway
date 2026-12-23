// The manual's three small behaviours: the chapter drawer on narrow windows, "On this page" following the
// reader, and screenshots opening full size.
(() => {
  const menu = document.getElementById("menu"), side = document.getElementById("side");
  menu?.addEventListener("click", () => {
    const open = side.classList.toggle("open");
    menu.setAttribute("aria-expanded", String(open));
  });

  const links = [...document.querySelectorAll(".toc a")];
  if (links.length) {
    const heads = links.map(a => document.getElementById(decodeURIComponent(a.hash.slice(1)))).filter(Boolean);
    const mark = () => {
      let cur = heads[0];
      for (const h of heads) if (h.getBoundingClientRect().top < 140) cur = h;
      links.forEach(a => a.classList.toggle("on", a.hash.slice(1) === cur?.id));
    };
    addEventListener("scroll", mark, { passive: true });
    mark();
  }

  const zoom = document.getElementById("zoom");
  const zImg = document.createElement("img"), zCap = zoom.querySelector("p");
  zImg.alt = "";
  zoom.prepend(zImg);
  document.querySelectorAll(".main img").forEach(img => {
    img.addEventListener("click", () => {
      zImg.src = img.src; zImg.alt = img.alt;
      zCap.textContent = img.closest("figure")?.querySelector("figcaption")?.textContent || img.alt || "";
      zoom.hidden = false;
    });
  });
  const close = () => { zoom.hidden = true; zImg.removeAttribute("src"); };
  zoom.addEventListener("click", close);
  addEventListener("keydown", e => { if (e.key === "Escape" && !zoom.hidden) close(); });
})();

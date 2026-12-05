// The Kargo Book — UI enhancements
//
// mdBook gives us a flat sidebar, no in-page navigation, and unstyled
// blockquotes and code blocks. This script adds, in order:
//
//   1. a brand lockup at the top of the sidebar
//   2. collapsible sidebar sections, with state remembered per reader
//   3. an "On this page" rail, with scroll tracking
//   4. status callouts and status pills, derived from the markdown convention
//   5. chrome bars on code blocks, carrying the language
//   6. a scrolled state on the top bar
//   7. a trimmed theme menu (Auto / Light / Dark rather than five names)
//
// Everything degrades to plain mdBook if this file fails to load: the markdown
// keeps its own meaning, which is the point of the emoji status convention.

(function () {
    "use strict";

    var STORE_KEY = "kargo-sidebar-sections";

    // Sections expanded on a first visit. Everything else starts folded.
    var DEFAULT_OPEN = { "Getting Started": true };

    var MARK =
        '<svg viewBox="0 0 64 64" aria-hidden="true" focusable="false">' +
        '<defs><linearGradient id="kargo-mark-grad" x1="0" y1="0" x2="1" y2="1">' +
        '<stop offset="0%" stop-color="#ffb020"/><stop offset="55%" stop-color="#ff7a3d"/>' +
        '<stop offset="100%" stop-color="#f2552c"/></linearGradient></defs>' +
        '<rect width="64" height="64" rx="16" fill="url(#kargo-mark-grad)"/>' +
        '<path d="M20 16h7.6v13L39.4 16h9.2L35.2 31.3 49 48h-9.6l-9-11.7-2.8 3v8.7H20z" fill="#fff"/>' +
        "</svg>";

    var STATUS = {
        "🟢": { cls: "is-done", label: "Done" },
        "🟡": { cls: "is-partial", label: "Partial" },
        "⚪": { cls: "is-planned", label: "Planned" },
        "🔴": { cls: "is-blocked", label: "Blocked" },
    };
    var EMOJI_RE = /(🟢|🟡|⚪|🔴)/g;

    function readStore() {
        try {
            return JSON.parse(localStorage.getItem(STORE_KEY)) || {};
        } catch (e) {
            return {};
        }
    }

    function writeStore(state) {
        try {
            localStorage.setItem(STORE_KEY, JSON.stringify(state));
        } catch (e) {
            /* private window, or storage disabled — folding still works for this page */
        }
    }

    /* 1. Brand lockup ---------------------------------------------------- */

    function addBrand() {
        var box = document.querySelector(".sidebar-scrollbox");
        if (!box || box.querySelector(".k-brand")) {
            return;
        }
        // Reuse the first sidebar link to find the book root, so the lockup
        // links correctly from any page depth.
        var first = box.querySelector(".chapter a[href]");
        var a = document.createElement("a");
        a.className = "k-brand";
        a.href = first ? first.getAttribute("href") : "index.html";
        a.innerHTML =
            '<span class="k-brand-mark">' +
            MARK +
            "</span>" +
            '<span class="k-brand-text">kargo</span>';
        box.insertBefore(a, box.firstChild);
    }

    /* 2. Collapsible sidebar sections ------------------------------------ */

    function foldSidebar() {
        var list = document.querySelector(".sidebar-scrollbox .chapter");
        if (!list) {
            return;
        }
        var titles = Array.prototype.slice.call(list.querySelectorAll(".part-title"));
        if (titles.length === 0) {
            return;
        }
        var state = readStore();

        titles.forEach(function (title) {
            var name = (title.textContent || "").trim();

            // Collect everything up to the next section heading.
            var items = [];
            var node = title.nextElementSibling;
            while (node && !node.classList.contains("part-title")) {
                items.push(node);
                node = node.nextElementSibling;
            }
            if (items.length === 0) {
                return;
            }

            var section = document.createElement("li");
            section.className = "k-section";

            var button = document.createElement("button");
            button.type = "button";
            button.className = "k-section-toggle";
            button.innerHTML =
                '<span class="k-section-name"></span><span class="k-caret"></span>';
            button.querySelector(".k-section-name").textContent = name;

            var holder = document.createElement("ol");
            holder.className = "k-section-items";
            items.forEach(function (item) {
                holder.appendChild(item);
            });

            section.appendChild(button);
            section.appendChild(holder);
            title.parentNode.replaceChild(section, title);

            // Default: everything folded except Getting Started, so the whole
            // book is visible at a glance instead of one long scroll. A section
            // holding the current page always opens, whatever was stored —
            // nobody wants to hunt for where they are.
            var hasCurrent = !!holder.querySelector("a.active");
            var remembered = Object.prototype.hasOwnProperty.call(state, name);
            var open = hasCurrent || (remembered ? state[name] : DEFAULT_OPEN[name] === true);

            button.setAttribute("aria-expanded", open ? "true" : "false");
            holder.hidden = !open;
            if (hasCurrent) {
                button.classList.add("has-current");
            }

            button.addEventListener("click", function () {
                var nowOpen = button.getAttribute("aria-expanded") !== "true";
                button.setAttribute("aria-expanded", nowOpen ? "true" : "false");
                holder.hidden = !nowOpen;
                var s = readStore();
                s[name] = nowOpen;
                writeStore(s);
            });
        });
    }

    /* 3. On this page ---------------------------------------------------- */

    function buildPageToc() {
        var content = document.getElementById("content");
        var main = content && content.querySelector("main");
        if (!main) {
            return;
        }
        var headings = Array.prototype.slice
            .call(main.querySelectorAll("h2[id], h3[id]"))
            .filter(function (h) {
                return (h.textContent || "").trim().length > 0;
            });
        if (headings.length < 2) {
            return;
        }

        // On a long reference page the full h2+h3 list becomes a wall of
        // near-identical entries that scrolls inside itself. Past this many,
        // show sections only — the rail is for orientation, not an index.
        if (headings.length > 15) {
            var topLevel = headings.filter(function (h) {
                return h.tagName === "H2";
            });
            if (topLevel.length >= 2) {
                headings = topLevel;
            }
        }

        var aside = document.createElement("aside");
        aside.className = "k-toc";
        aside.setAttribute("aria-label", "On this page");

        var title = document.createElement("p");
        title.className = "k-toc-title";
        title.textContent = "On this page";

        var ul = document.createElement("ul");
        var links = [];

        headings.forEach(function (h) {
            var li = document.createElement("li");
            li.className = "k-toc-" + h.tagName.toLowerCase();
            var a = document.createElement("a");
            a.href = "#" + h.id;
            // Strip the anchor glyph mdBook injects into heading links.
            a.textContent = (h.textContent || "").replace(/§\s*$/, "").trim();
            li.appendChild(a);
            ul.appendChild(li);
            links.push({ a: a, h: h });
        });

        // The Command Reference is 39 sections of `kargo <something>`; at that
        // length the rail needs to be compact rather than truncated, since
        // every entry is a real destination.
        if (links.length > 20) {
            aside.classList.add("is-dense");
        }

        aside.appendChild(title);
        aside.appendChild(ul);
        content.appendChild(aside);

        // Scroll tracking: the active entry is the last heading above the fold
        // line, so the rail reflects what you are reading rather than what is
        // merely visible.
        var current = null;
        var queued = false;

        function sync() {
            queued = false;
            var line =
                (parseInt(getComputedStyle(document.documentElement).getPropertyValue("--menu-bar-height"), 10) || 56) + 80;
            var active = links[0];
            for (var i = 0; i < links.length; i++) {
                if (links[i].h.getBoundingClientRect().top <= line) {
                    active = links[i];
                } else {
                    break;
                }
            }
            // At the very bottom, prefer the last entry.
            if (window.innerHeight + window.scrollY >= document.body.scrollHeight - 4) {
                active = links[links.length - 1];
            }
            if (active !== current) {
                if (current) {
                    current.a.classList.remove("is-active");
                }
                active.a.classList.add("is-active");
                current = active;
            }
        }

        function onScroll() {
            if (!queued) {
                queued = true;
                requestAnimationFrame(sync);
            }
        }

        window.addEventListener("scroll", onScroll, { passive: true });
        window.addEventListener("resize", onScroll, { passive: true });
        sync();
    }

    /* 4. Status callouts and pills --------------------------------------- */

    function dot(kind) {
        var s = document.createElement("span");
        s.className = "k-dot " + kind.cls;
        s.setAttribute("role", "img");
        s.setAttribute("aria-label", kind.label);
        return s;
    }

    function pill(kind, label) {
        var s = document.createElement("span");
        s.className = "k-pill " + kind.cls;
        s.textContent = label || kind.label;
        return s;
    }

    // Replace status emoji inside a container with styled dots, leaving the
    // surrounding prose intact.
    function dotsInside(root) {
        var walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, null);
        var texts = [];
        var node;
        while ((node = walker.nextNode())) {
            if (EMOJI_RE.test(node.nodeValue)) {
                texts.push(node);
            }
            EMOJI_RE.lastIndex = 0;
        }
        texts.forEach(function (text) {
            var frag = document.createDocumentFragment();
            var parts = text.nodeValue.split(EMOJI_RE);
            parts.forEach(function (part) {
                if (STATUS[part]) {
                    frag.appendChild(dot(STATUS[part]));
                } else if (part) {
                    frag.appendChild(document.createTextNode(part));
                }
            });
            text.parentNode.replaceChild(frag, text);
        });
    }

    function decorateStatus() {
        var main = document.querySelector("#content main");
        if (!main) {
            return;
        }

        // Status callouts: a blockquote opening with "Status:".
        Array.prototype.forEach.call(main.querySelectorAll("blockquote"), function (bq) {
            var text = (bq.textContent || "").trim();
            if (!/^Status:/.test(text)) {
                return;
            }
            var match = text.match(EMOJI_RE);
            EMOJI_RE.lastIndex = 0;
            bq.classList.add("k-status");
            if (match && STATUS[match[0]]) {
                bq.classList.add(STATUS[match[0]].cls);
            }
            dotsInside(bq);
        });

        // Table cells: a cell that is only an emoji becomes a labelled pill;
        // a cell with prose keeps the prose and gets a dot.
        Array.prototype.forEach.call(main.querySelectorAll("td"), function (td) {
            var raw = (td.textContent || "").trim();
            if (!raw) {
                return;
            }
            if (STATUS[raw]) {
                td.textContent = "";
                td.appendChild(pill(STATUS[raw]));
                td.classList.add("k-status-cell");
                return;
            }
            if (EMOJI_RE.test(raw)) {
                EMOJI_RE.lastIndex = 0;
                dotsInside(td);
            }
            EMOJI_RE.lastIndex = 0;
        });

        // Any remaining emoji in prose (list items, headings) get dots too.
        Array.prototype.forEach.call(
            main.querySelectorAll("p, li, h2, h3"),
            function (el) {
                if (el.closest("blockquote.k-status") || el.closest("td")) {
                    return;
                }
                if (EMOJI_RE.test(el.textContent || "")) {
                    EMOJI_RE.lastIndex = 0;
                    dotsInside(el);
                }
                EMOJI_RE.lastIndex = 0;
            }
        );
    }

    /* 5. Code block chrome ----------------------------------------------- */

    var LANG_LABEL = {
        bash: "shell",
        sh: "shell",
        console: "shell",
        toml: "TOML",
        json: "JSON",
        yaml: "YAML",
        kotlin: "Kotlin",
        rust: "Rust",
        swift: "Swift",
        java: "Java",
        js: "JavaScript",
        javascript: "JavaScript",
        xml: "XML",
        dockerfile: "Dockerfile",
        text: "",
        plain: "",
    };

    function decorateCode() {
        var main = document.querySelector("#content main");
        if (!main) {
            return;
        }
        Array.prototype.forEach.call(main.querySelectorAll("pre"), function (pre) {
            if (pre.parentElement && pre.parentElement.classList.contains("k-code")) {
                return;
            }
            var code = pre.querySelector("code");
            if (!code || code.classList.contains("language-mermaid")) {
                return;
            }

            var lang = "";
            Array.prototype.forEach.call(code.classList, function (c) {
                if (c.indexOf("language-") === 0) {
                    lang = c.slice(9);
                }
            });
            var label = LANG_LABEL.hasOwnProperty(lang) ? LANG_LABEL[lang] : lang;

            var wrap = document.createElement("div");
            wrap.className = "k-code";
            var head = document.createElement("div");
            head.className = "k-code-head";
            head.innerHTML =
                '<span class="k-code-dots"><i></i><i></i><i></i></span>' +
                '<span class="k-code-lang"></span>';
            head.querySelector(".k-code-lang").textContent = label || "";

            pre.parentNode.insertBefore(wrap, pre);
            wrap.appendChild(head);
            wrap.appendChild(pre);
        });
    }

    /* 6. Top bar scrolled state ------------------------------------------ */

    function trackScroll() {
        var bar = document.getElementById("menu-bar");
        if (!bar) {
            return;
        }
        var queued = false;

        function sync() {
            queued = false;
            bar.classList.toggle("k-scrolled", window.scrollY > 4);
        }

        window.addEventListener(
            "scroll",
            function () {
                if (!queued) {
                    queued = true;
                    requestAnimationFrame(sync);
                }
            },
            { passive: true }
        );
        sync();
    }

    /* 7. Trim the theme menu -------------------------------------------- */

    function simplifyThemes() {
        var list = document.getElementById("theme-list");
        if (!list) {
            return;
        }
        var keep = { default_theme: "Auto", light: "Light", navy: "Dark" };
        Array.prototype.forEach.call(list.querySelectorAll("button.theme"), function (btn) {
            if (keep.hasOwnProperty(btn.id)) {
                btn.textContent = keep[btn.id];
            } else if (btn.parentElement) {
                // `rust`, `coal` and `ayu` render identically to the two we
                // keep, so offering five names is noise.
                btn.parentElement.hidden = true;
            }
        });
    }

    /* Run ---------------------------------------------------------------- */

    function init() {
        try {
            addBrand();
            foldSidebar();
            simplifyThemes();
            decorateStatus();
            decorateCode();
            buildPageToc();
            trackScroll();
        } catch (e) {
            if (window.console) {
                console.warn("[kargo-book] UI enhancement failed:", e);
            }
        }
    }

    if (document.readyState === "loading") {
        document.addEventListener("DOMContentLoaded", init);
    } else {
        init();
    }
})();

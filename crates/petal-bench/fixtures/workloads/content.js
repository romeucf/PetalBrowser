"use strict";

const main = document.querySelector("main");
const text = [
    "The footpath follows the river before climbing toward the old stone bridge.",
    "Field notes record the surrounding trees, the shallow water, and the changing light.",
    "The survey team returned along the marked route and compared observations at the station.",
    "Each entry belongs to the same fixed collection of synthetic observations.",
];

function append(parent, tag, content) {
    const node = document.createElement(tag);
    node.textContent = content;
    parent.append(node);
    return node;
}

switch (document.body.dataset.profile) {
    case "article":
        append(main, "h1", "River survey");
        for (let section = 0; section < 40; section++) {
            const article = append(main, "article", "");
            append(article, "h2", `Field report ${section + 1}`);
            for (const paragraph of text) append(article, "p", paragraph);
        }
        break;
    case "dashboard": {
        append(main, "h1", "Survey inventory");
        const table = append(main, "table", "");
        const header = table.createTHead().insertRow();
        for (const name of ["Station", "Readings", "Distance", "Notes"]) append(header, "th", name);
        const rows = table.createTBody();
        for (let station = 1; station <= 180; station++) {
            const row = rows.insertRow();
            append(row, "td", `Station ${station}`);
            append(row, "td", String((station * 29) % 200));
            append(row, "td", `${station * 10} m`);
            append(row, "td", text[station % text.length]);
        }
        break;
    }
    case "catalog": {
        append(main, "h1", "Color catalog");
        const grid = append(main, "div", "");
        grid.className = "catalog";
        for (let item = 1; item <= 96; item++) {
            const card = append(grid, "article", "");
            card.className = "card";
            const swatch = append(card, "div", "");
            swatch.className = "swatch";
            const hue = (item * 47) % 360;
            swatch.style.background = `linear-gradient(145deg, hsl(${hue} 65% 35%), hsl(${hue} 55% 70%))`;
            append(card, "h2", `Sample ${item}`);
            append(card, "p", text[item % text.length]);
        }
        break;
    }
    case "discussion":
        append(main, "h1", "Survey discussion");
        for (let post = 1; post <= 72; post++) {
            const article = append(main, "article", "");
            append(article, "h2", `Note ${post}`);
            append(article, "p", text[post % text.length]);
            append(article, "blockquote", text[(post + 1) % text.length]);
            append(article, "blockquote", text[(post + 2) % text.length]);
        }
        break;
}

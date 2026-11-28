"use strict";

const slot = document.querySelector(".sponsored");
const title = document.createElement("h2");
title.textContent = "Synthetic sponsored slot";
slot.append(title);

const entries = document.createElement("ul");
for (let item = 1; item <= 24; item++) {
    const entry = document.createElement("li");
    entry.textContent = `Synthetic sponsor item ${item}`;
    entries.append(entry);
}
slot.append(entries);

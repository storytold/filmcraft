// Saves in a page that hosts the app. Runs in page host mode (`data-host="page"` on the canvas, packaging/web/README.md).
// - Save As says so (`saveAs: true`) once the page has the project too, and a Save does not (#6775).
// - Save a Copy and an export are not a Save of the project: they come as `export: true` once the page said that it
//   stores exports, and not at all before (the browser downloads them).
// - The page opens another project between a project's first save and the hand-over of the saved file: the page still
//   gets the saved project, as its document (`saveAs: true`).
export async function checkHostSave({ send, evaluate, navigate, url }) {
  const report = { gates: {}, cases: [] };
  // The app looks for `data-host` when it starts, from a module script: after the document is parsed, so after this.
  const { identifier } = await send("Page.addScriptToEvaluateOnNewDocument", {
    source: `addEventListener("readystatechange", () => {
      const canvas = document.getElementById("filmcraft_canvas");
      if (document.readyState !== "interactive" || !canvas) return;
      canvas.dataset.host = "page";
      window.__saves = [];
      canvas.addEventListener("filmcraft:save", (e) => window.__saves.push({ name: e.detail.name, saveAs: e.detail.saveAs, export: e.detail.export, text: new TextDecoder().decode(e.detail.bytes) }));
    }, true);`,
  });
  try {
    await navigate(url);
    await evaluate('filmcraft.execute("file.newProject", {name: "Incoming"})');
    await evaluate('filmcraft.execute("file.newBin", {name: "Incoming bin"})');
    await evaluate('filmcraft.execute("file.saveAs", {path: "/projects/Incoming source.fcproj"})');
    await evaluate('(async () => { window.__incoming = (await filmcraft.readFile("/projects/Incoming source.fcproj")).slice(); })()');
    // What the page hears of the File menu's `id`. In a browser Save As asks for no name, so every save has the project's.
    const menuSave = (id) => evaluate(`(async () => {
      window.__saves.length = 0;
      await filmcraft.request("ui.menu.invoke", {id: ${JSON.stringify(id)}});
      const deadline = performance.now() + 30000;
      while (!window.__saves.length) {
        if (performance.now() > deadline) throw new Error("nothing was saved");
        await new Promise(requestAnimationFrame);
      }
      return window.__saves.map((s) => ({name: s.name, saveAs: s.saveAs}));
    })()`);
    await evaluate('filmcraft.execute("file.newProject", {name: "Reel"})');
    const saves = [await menuSave("file.save"), await menuSave("file.save"), await menuSave("file.saveAs"), await menuSave("file.save")];
    report.cases.push({ key: "saveAsAgain", saves });
    report.gates.saveAsAgain = JSON.stringify(saves) === JSON.stringify([true, false, true, false].map((saveAs) => [{ name: "Reel.fcproj", saveAs }]));
    // What the page hears of a copy of the project, an EDL of its sequence and a Save, all written in this order.
    const copies = () => evaluate(`(async () => {
      window.__saves.length = 0;
      await filmcraft.execute("file.saveCopy", {path: "/projects/Reel copy.fcproj"});
      await filmcraft.execute("file.exportEdl", {path: "/exports/Reel.edl"});
      await filmcraft.execute("file.save");
      const deadline = performance.now() + 30000;
      while (!window.__saves.some((s) => s.name === "Reel.fcproj")) {
        if (performance.now() > deadline) throw new Error("nothing was saved");
        await new Promise(requestAnimationFrame);
      }
      return window.__saves.map((s) => [s.name, s.saveAs, s.export]);
    })()`);
    await evaluate('filmcraft.execute("file.newSequence", {name: "Reel"})');
    const saved = ["Reel.fcproj", false, false];
    const heard = { copiesDownload: await copies() };
    await evaluate('document.getElementById("filmcraft_canvas").dispatchEvent(new CustomEvent("filmcraft:host", {detail: {export: true}}))');
    heard.copiesAreExports = await copies();
    report.cases.push({ key: "copies", ...heard });
    report.gates.copiesDownload = JSON.stringify(heard.copiesDownload) === JSON.stringify([saved]);
    report.gates.copiesAreExports = JSON.stringify(heard.copiesAreExports) === JSON.stringify([["Reel copy.fcproj", false, true], ["Reel.edl", false, true], saved]);
    for (const [key, project, incoming] of [["sameName", "Cut", "Cut"], ["otherName", "Edit", "Trailer"]]) {
      await evaluate(`filmcraft.execute("file.newProject", {name: ${JSON.stringify(project)}})`);
      await evaluate('filmcraft.execute("file.newBin", {name: "Saved bin"})');
      await evaluate('filmcraft.request("ui.menu.invoke", {id: "file.closeProject"})');
      const seen = await evaluate(`(async () => {
        window.__saves.length = 0;
        const answered = filmcraft.request("ui.dialog.confirm", {dialog: "top", choice: "save"});
        const deadline = performance.now() + 30000;
        while (!filmcraft.files().some((f) => f.path === ${JSON.stringify(`/projects/${project}.fcproj`)})) {
          if (performance.now() > deadline) throw new Error("the prompt saved nothing");
          await new Promise(requestAnimationFrame);
        }
        const savesBefore = window.__saves.length;
        document.getElementById("filmcraft_canvas").dispatchEvent(new CustomEvent("filmcraft:open", {detail: {name: ${JSON.stringify(`${incoming}.fcproj`)}, bytes: window.__incoming}}));
        await answered;
        while (!JSON.stringify(await filmcraft.execute("project.inspect")).includes("Incoming bin") || !window.__saves.length) {
          if (performance.now() > deadline) throw new Error("the page's project never opened, or nothing was saved");
          await new Promise(requestAnimationFrame);
        }
        return {savesBefore, saves: window.__saves.map((s) => ({name: s.name, saveAs: s.saveAs, saved: s.text.includes("Saved bin"), incoming: s.text.includes("Incoming bin")}))};
      })()`);
      report.cases.push({ key, ...seen });
      // opened in time to be mistaken for the save: otherwise this shows nothing
      report.gates[`${key}Between`] = seen.savesBefore === 0;
      const [save] = seen.saves;
      report.gates[`${key}Bytes`] = seen.saves.length === 1 && save.name === `${project}.fcproj` && save.saved && !save.incoming;
      report.gates[`${key}SaveAs`] = save.saveAs === true;
    }
  } finally {
    await send("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  }
  report.ok = Object.values(report.gates).every(Boolean);
  return report;
}

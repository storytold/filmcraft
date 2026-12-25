// The page hosting the app opens another project between a project's first save and the hand-over of the saved file:
// the page still gets the saved project, as its document (`saveAs: true`).
// Runs in page host mode (`data-host="page"` on the canvas, packaging/web/README.md).
export async function checkHostSave({ send, evaluate, navigate, url }) {
  const report = { gates: {}, cases: [] };
  // The app looks for `data-host` when it starts, from a module script: after the document is parsed, so after this.
  const { identifier } = await send("Page.addScriptToEvaluateOnNewDocument", {
    source: `addEventListener("readystatechange", () => {
      const canvas = document.getElementById("filmcraft_canvas");
      if (document.readyState !== "interactive" || !canvas) return;
      canvas.dataset.host = "page";
      window.__saves = [];
      canvas.addEventListener("filmcraft:save", (e) => window.__saves.push({ name: e.detail.name, saveAs: e.detail.saveAs, text: new TextDecoder().decode(e.detail.bytes) }));
    }, true);`,
  });
  try {
    await navigate(url);
    await evaluate('filmcraft.execute("file.newProject", {name: "Incoming"})');
    await evaluate('filmcraft.execute("file.newBin", {name: "Incoming bin"})');
    await evaluate('filmcraft.execute("file.saveAs", {path: "/projects/Incoming source.fcproj"})');
    await evaluate('(async () => { window.__incoming = (await filmcraft.readFile("/projects/Incoming source.fcproj")).slice(); })()');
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
    // The page's document is Trailer now. The user opens a project of their own under that name: the page never sent
    // it, so its first save is new to the page (`saveAs: true`).
    const own = await evaluate(`(async () => {
      window.__saves.length = 0;
      await filmcraft.execute("file.save");
      await filmcraft.openProject(new File([window.__incoming], "Trailer.fcproj"));
      await filmcraft.execute("file.save");
      await filmcraft.execute("file.save");
      const deadline = performance.now() + 30000;
      while (window.__saves.length < 3 && performance.now() < deadline) await new Promise(requestAnimationFrame);
      return window.__saves.map((s) => [s.name, s.saveAs]);
    })()`);
    report.cases.push({ key: "ownFile", saves: own });
    report.gates.ownFileUnderTheDocumentsName = JSON.stringify(own) === JSON.stringify([false, true, false].map((saveAs) => ["Trailer.fcproj", saveAs]));
    // The page sends a project, its document again or another one, and a Save follows in the same frame: the page has it.
    for (const [key, name] of [["savedAsItOpenedAgain", "Trailer.fcproj"], ["savedAsItOpened", "Next.fcproj"]]) {
      const saves = await evaluate(`(async () => {
        window.__saves.length = 0;
        document.getElementById("filmcraft_canvas").dispatchEvent(new CustomEvent("filmcraft:open", {detail: {name: ${JSON.stringify(name)}, bytes: window.__incoming}}));
        await filmcraft.execute("file.save");
        const deadline = performance.now() + 30000;
        while (!window.__saves.length && performance.now() < deadline) await new Promise(requestAnimationFrame);
        return window.__saves.map((s) => [s.name, s.saveAs]);
      })()`);
      report.cases.push({ key, saves });
      report.gates[key] = JSON.stringify(saves) === JSON.stringify([[name, false]]);
    }
  } finally {
    await send("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  }
  report.ok = Object.values(report.gates).every(Boolean);
  return report;
}

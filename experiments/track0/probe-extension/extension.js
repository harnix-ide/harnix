const vscode = require("vscode");

let channel;

function log(message) {
  if (channel) {
    channel.appendLine(message);
  }
}

async function timed(name, fn) {
  const started = Date.now();
  try {
    const detail = await fn();
    return { step: name, ok: true, detail: String(detail || ""), durationMs: Date.now() - started };
  } catch (err) {
    return { step: name, ok: false, detail: String((err && err.message) || err), durationMs: Date.now() - started };
  }
}

function firstFolder() {
  const folders = vscode.workspace.workspaceFolders;
  if (!folders || folders.length === 0) {
    throw new Error("no workspace folder open");
  }
  return folders[0];
}

async function readRemoteFile() {
  firstFolder();
  const found = await vscode.workspace.findFiles("**/*.md", null, 1);
  if (found.length === 0) {
    throw new Error("no .md file found in workspace");
  }
  const bytes = await vscode.workspace.fs.readFile(found[0]);
  return "read " + found[0].path + ", " + bytes.length + " bytes";
}

async function writeRemoteFile() {
  const folder = firstFolder();
  const uri = vscode.Uri.joinPath(folder.uri, ".harnix-probe-write.txt");
  const text = "harnix probe write ok\n";
  await vscode.workspace.fs.writeFile(uri, Buffer.from(text, "utf8"));
  const back = await vscode.workspace.fs.readFile(uri);
  const readBack = Buffer.from(back).toString("utf8");
  if (readBack !== text) {
    throw new Error("write then read back does not match");
  }
  return "wrote and re-read " + uri.path;
}

async function runTerminalCommand() {
  const terminal = vscode.window.createTerminal("Harnix Probe");
  terminal.show();
  terminal.sendText("echo harnix-probe-ok");
  return "echo sent to integrated terminal; reading terminal output back through the API is not available (this is a probe finding, not a failure of the send)";
}

async function invokeCommand() {
  const editor = vscode.window.activeTextEditor;
  if (editor) {
    await vscode.commands.executeCommand("editor.action.formatDocument");
    return "editor.action.formatDocument executed on the active editor";
  }
  await vscode.commands.executeCommand("workbench.action.files.saveAll");
  return "workbench.action.files.saveAll executed (no active editor)";
}

async function subscribeEvents() {
  let diagnosticEvents = 0;
  let saveEvents = 0;
  const d1 = vscode.languages.onDidChangeDiagnostics(() => {
    diagnosticEvents += 1;
  });
  const d2 = vscode.workspace.onDidSaveTextDocument(() => {
    saveEvents += 1;
  });
  try {
    await vscode.commands.executeCommand("workbench.action.files.saveAll");
    await new Promise((resolve) => setTimeout(resolve, 800));
    return "listeners registered; in the window: diagnostics events=" + diagnosticEvents + ", save events=" + saveEvents;
  } finally {
    d1.dispose();
    d2.dispose();
  }
}

const steps = [
  ["readRemoteFile", readRemoteFile],
  ["writeRemoteFile", writeRemoteFile],
  ["runTerminalCommand", runTerminalCommand],
  ["invokeCommand", invokeCommand],
  ["subscribeEvents", subscribeEvents],
];

async function runSingle(name, fn) {
  const result = await timed(name, fn);
  log(JSON.stringify(result));
  return result;
}

async function runAll() {
  if (channel) {
    channel.show();
  }
  log("Harnix probe run started");
  const results = [];
  for (const [name, fn] of steps) {
    const result = await timed(name, fn);
    results.push(result);
    log(JSON.stringify(result));
  }
  try {
    const folder = firstFolder();
    const uri = vscode.Uri.joinPath(folder.uri, ".harnix-probe-result.json");
    await vscode.workspace.fs.writeFile(uri, Buffer.from(JSON.stringify(results, null, 2), "utf8"));
    log("results written to " + uri.path);
  } catch (err) {
    log("could not write result file: " + String((err && err.message) || err));
  }
  log("Harnix probe run finished");
  return results;
}

function activate(context) {
  channel = vscode.window.createOutputChannel("Harnix Probe");
  context.subscriptions.push(channel);
  context.subscriptions.push(vscode.commands.registerCommand("harnixProbe.runAll", runAll));
  for (const [name, fn] of steps) {
    const commandId = "harnixProbe." + name;
    context.subscriptions.push(
      vscode.commands.registerCommand(commandId, () => runSingle(name, fn))
    );
  }
}

function deactivate() {
  if (channel) {
    channel.dispose();
  }
}

module.exports = { activate, deactivate };
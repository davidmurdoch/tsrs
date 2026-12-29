// Node owns the native TypeScript transport. Share one immutable snapshot across
// the solution and the additional verification projects, including SvelteKit.
import { globSync, readFileSync, realpathSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve, dirname } from "node:path";
import ts from "typescript";
import {
  API,
  DiagnosticCategory,
  formatDiagnostics,
  sortAndDeduplicateDiagnostics,
  type Diagnostic,
  type ParsedCommandLine,
} from "tsrs/sync";
import { createFileSystemLayer } from "tsrs/fs";
import { internalHelpers as kit } from "svelte2tsx";

const [app, ...roots] = process.argv.slice(2);
if (!app)
  throw new Error(
    "Expected a SvelteKit application directory followed by optional project roots",
  );
const web = resolve(app, "tsconfig.json");
function svelteTypes(from: string) {
  const manifest = createRequire(resolve(from, "package.json")).resolve(
    "svelte/package.json",
  );
  return realpathSync(resolve(dirname(manifest), "types/index.d.ts"));
}
const kitFiles = {
  paramsPath: "src/params",
  serverHooksPath: "src/hooks.server",
  clientHooksPath: "src/hooks.client",
  universalHooksPath: "src/hooks",
};

function projectGraph(api: API, roots: string[]) {
  const configs = new Map<string, ParsedCommandLine>();
  const active = new Set<string>();
  function visit(path: string) {
    const file = path.endsWith(".json") ? path : resolve(path, "tsconfig.json");
    if (active.has(file))
      throw new Error("Circular project reference: " + file);
    if (configs.has(file)) return;
    active.add(file);
    const project = api.parseConfigFile(file);
    configs.set(file, project);
    for (const ref of project.projectReferences ?? []) visit(ref.path);
    active.delete(file);
  }
  for (const root of roots) visit(resolve(root));
  return configs;
}

// svelte-check masks Svelte's catch-all declaration so missing components
// produce TS2307. Do it in memory, without modifying installed packages.
function webLayer(project: ParsedCommandLine) {
  const declarations = new Set([
    svelteTypes(app),
    svelteTypes(import.meta.dirname),
  ]);
  const entries: [string, string][] = Array.from(declarations, (types) => [
    types,
    readFileSync(types, "utf8").replace(
      /declare module (['"])\*\.svelte\1 \{[\s\S]*?\n\}/g,
      (match) => match.replace(/[^\r\n]/g, " "),
    ),
  ]);
  const restore = new Map<
    string,
    (pos: ts.LineAndCharacter) => ts.LineAndCharacter
  >();
  for (const file of project.fileNames) {
    if (!kit.isKitFile(file, kitFiles)) continue;
    const source = ts.createSourceFile(
      file,
      readFileSync(file, "utf8"),
      ts.ScriptTarget.Latest,
      true,
    );
    const mapped = kit.upsertKitFile(ts, file, kitFiles, () => source);
    if (!mapped) continue;
    entries.push([file, mapped.text]);
    const generated = ts.createSourceFile(
      file,
      mapped.text,
      ts.ScriptTarget.Latest,
    );
    restore.set(file, ({ line, character }) => {
      const offset = generated.getPositionOfLineAndCharacter(line, character);
      const original = kit.toOriginalPos(offset, mapped.addedCode);
      return source.getLineAndCharacterOfPosition(original.pos);
    });
  }
  function remap(issue: Diagnostic) {
    const position = issue.fileName && restore.get(issue.fileName);
    if (position && issue.startPosition)
      issue.startPosition = position(issue.startPosition);
    if (position && issue.endPosition)
      issue.endPosition = position(issue.endPosition);
    issue.relatedInformation?.forEach(remap);
  }
  return { fileSystem: createFileSystemLayer(entries), remap, declarations };
}

const api = new API({
  tsserverPath: process.env.TSRS_BINARY ?? resolve(import.meta.dirname, "tsrs"),
  cwd: process.cwd(),
  runExternalCode: true,
});
try {
  const configs = projectGraph(api, [...roots, app]);
  const project = configs.get(web);
  if (!project) throw new Error("Missing web project");
  const components = new Set<string>(
    project.fileNames.filter((f) => f.endsWith(".svelte")),
  );
  for (const path of globSync("src/**/*.svelte", { cwd: app }))
    if (!components.has(resolve(app, path)))
      throw new Error(
        "Svelte component missing from TypeScript project: " + path,
      );
  const { fileSystem, remap, declarations } = webLayer(project);
  const snapshot = api.createSnapshot({
    openProjects: [...configs.keys()],
    fileSystem,
  });
  const diagnostics: Diagnostic[] = [];
  const checked = new Set<string>();
  for (const [file, config] of configs) {
    const program = snapshot.getConfiguredProject(file)?.program;
    if (!program) throw new Error("Missing TypeScript project: " + file);
    const sources = new Set<string>(program.getSourceFileNames());
    if (file === web)
      for (const path of components)
        if (!sources.has(path))
          throw new Error("Missing Svelte source: " + path);
    for (const path of sources) {
      if (
        path.endsWith("/node_modules/svelte/types/index.d.ts") &&
        !declarations.has(realpathSync(path))
      )
        throw new Error(
          "Unexpected Svelte declarations in type-check project: " + path,
        );
    }
    diagnostics.push(
      ...config.errors,
      ...program.getConfigFileParsingDiagnostics(),
      ...program.getProgramDiagnostics(),
      ...program.getSyntacticDiagnostics(),
      ...program.getGlobalDiagnostics(),
      ...program.getSemanticDiagnostics(),
    );
    if (config.options.declaration || config.options.composite)
      diagnostics.push(...program.getDeclarationDiagnostics());
    for (const input of config.fileNames) checked.add(input);
  }
  snapshot.dispose();
  const issues = sortAndDeduplicateDiagnostics(diagnostics);
  issues.forEach(remap);
  if (issues.length)
    process.stderr.write(
      formatDiagnostics(issues, {
        getCurrentDirectory: () => process.cwd(),
        getCanonicalFileName: (file) => file,
        getNewLine: () => "\n",
      }),
    );
  const errors = issues.filter(
    (issue) => issue.category === Number(DiagnosticCategory.Error),
  );
  console.log(
    `[type-check] TSRS checked ${checked.size} inputs across ${configs.size} projects including ${components.size} Svelte components, ${errors.length} errors`,
  );
  if (errors.length) process.exitCode = 1;
} finally {
  api.close();
}

import { readSnapshot, SnapshotError } from "./snapshot.ts";

try {
  console.log(JSON.stringify(await readSnapshot()));
} catch (error) {
  console.error(error instanceof SnapshotError ? error.code : "SNAPSHOT_FAILED");
  process.exitCode = 1;
}

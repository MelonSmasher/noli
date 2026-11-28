import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { chmodSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { Database } from 'bun:sqlite';

// Match noli-server/bundled_skills.rs::seed_routing_hints: these are shipped
// routing hints, not synthetic model completions or a replacement skill loader.
const [agentDir, sdkPackage, serializedSkills] = process.argv.slice(2);
const skills = JSON.parse(serializedSkills);
assert.ok(Array.isArray(skills) && skills.length > 0);
const prompt = readFileSync(join(sdkPackage, 'src/prompts/skills/compress-description.md'));
const database = join(agentDir, 'skill-descriptions.db');
const db = new Database(database, { create: true });
try {
  chmodSync(database, 0o600);
  db.exec('PRAGMA busy_timeout=250; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;');
  db.exec('CREATE TABLE IF NOT EXISTS skill_descriptions (key TEXT PRIMARY KEY, description TEXT NOT NULL)');
  const insert = db.prepare('INSERT OR IGNORE INTO skill_descriptions (key, description) VALUES (?, ?)');
  const present = db.prepare('SELECT description FROM skill_descriptions WHERE key = ?');
  db.transaction(() => {
    for (const { name, description, hint } of skills) {
      assert.ok(typeof name === 'string' && typeof description === 'string' && typeof hint === 'string');
      assert.ok(hint.length > 0 && hint.length <= 160 && hint.split(/\s+/).length <= 12 && !hint.includes('\n'));
      const key = createHash('sha256').update(prompt).update('\0').update(name).update('\0').update(description).digest('hex');
      insert.run(key, hint);
      assert.ok(present.get(key)?.description);
    }
  })();
  console.log(JSON.stringify({ seededSkillHints: skills.length }));
} finally { db.close(); }

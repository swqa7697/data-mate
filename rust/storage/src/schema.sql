CREATE TABLE IF NOT EXISTS installation (
   singleton INTEGER PRIMARY KEY CHECK(singleton=1), schema_version INTEGER NOT NULL CHECK(schema_version=1),
   installation_id TEXT NOT NULL, root_digest TEXT NOT NULL, generation INTEGER NOT NULL CHECK(generation>=0));
   CREATE TABLE IF NOT EXISTS profiles (
   id TEXT PRIMARY KEY, alias TEXT NOT NULL UNIQUE, settings BLOB NOT NULL CHECK(length(settings)<=1048576),
   credential_ref TEXT UNIQUE, UNIQUE(id,credential_ref),
   FOREIGN KEY(credential_ref,id) REFERENCES bundles(reference,connection_id) DEFERRABLE INITIALLY DEFERRED);
   CREATE TABLE IF NOT EXISTS bundles (
   reference TEXT PRIMARY KEY, connection_id TEXT NOT NULL UNIQUE, version INTEGER NOT NULL CHECK(version=1),
   ciphertext BLOB NOT NULL CHECK(length(ciphertext)>0 AND length(ciphertext)<=4194337), UNIQUE(reference,connection_id),
   FOREIGN KEY(connection_id,reference) REFERENCES profiles(id,credential_ref) DEFERRABLE INITIALLY DEFERRED);
   CREATE TABLE IF NOT EXISTS keyset (
   singleton INTEGER PRIMARY KEY CHECK(singleton=1), account TEXT NOT NULL, phase TEXT NOT NULL CHECK(phase IN ('intent','ready')),
   fingerprint TEXT NOT NULL, reserved INTEGER NOT NULL CHECK(reserved BETWEEN 0 AND 1000000));

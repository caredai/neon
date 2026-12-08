# Pigeon builds PostgreSQL 17 (verification baseline) and 19 only.
local SUPPORTED_VERSIONS = [17, 19];

# If we receive the pg_version with a leading "v", ditch it.
local pg_version = std.strReplace(std.extVar('pg_version'), 'v', '');
local pg_version_num = std.parseInt(pg_version);

assert std.setMember(pg_version_num, SUPPORTED_VERSIONS) :
       std.format('%s is an unsupported Postgres version: %s',
                  [pg_version, std.toString(SUPPORTED_VERSIONS)]);

{
  PG_MAJORVERSION: pg_version,
  PG_MAJORVERSION_NUM: pg_version_num,
}

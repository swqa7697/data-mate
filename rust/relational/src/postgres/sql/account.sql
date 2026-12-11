WITH roles AS MATERIALIZED (
 SELECT oid,rolsuper,rolcreaterole,rolcreatedb,rolreplication,rolname,pg_catalog.pg_has_role(session_user,oid,'SET') AS assumable FROM pg_catalog.pg_roles
 WHERE pg_catalog.pg_has_role(session_user,oid,'SET') OR pg_catalog.pg_has_role(session_user,oid,'USAGE')
), db AS (SELECT oid,datdba FROM pg_catalog.pg_database WHERE datname=current_database()),
 table_privileges AS (
 SELECT string_agg(p.privilege_type,',') AS disallowed,
 string_agg(p.privilege_type,',') FILTER (WHERE p.privilege_type<>'UPDATE') AS disallowed_settings
 FROM db,LATERAL pg_catalog.aclexplode(pg_catalog.acldefault('r',db.datdba)) p
 WHERE p.grantee=db.datdba AND p.privilege_type<>'SELECT'
)
SELECT CASE WHEN EXISTS (SELECT FROM roles WHERE assumable AND (rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication))
 OR EXISTS (SELECT FROM roles r,pg_catalog.pg_roles capability
 WHERE pg_catalog.starts_with(capability.rolname::text,'pg_')
 AND capability.rolname NOT IN ('pg_read_all_data','pg_monitor','pg_read_all_settings','pg_read_all_stats','pg_stat_scan_tables','pg_use_reserved_connections')
 AND pg_catalog.pg_has_role(r.oid,capability.oid,'USAGE')) THEN 'administrative role capabilities'
 WHEN EXISTS (SELECT FROM pg_catalog.pg_auth_members m JOIN roles r ON r.oid=m.member WHERE m.admin_option) THEN 'role administration grants'
 WHEN EXISTS (SELECT FROM roles r,pg_catalog.pg_shdepend d,db
 WHERE d.refclassid='pg_catalog.pg_authid'::regclass AND d.deptype='o'
 AND (d.dbid=db.oid OR d.dbid=0) AND pg_catalog.pg_has_role(r.oid,d.refobjid,'USAGE')
 AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend local JOIN pg_catalog.pg_namespace n ON n.oid=local.refobjid
 WHERE local.classid=d.classid AND local.objid=d.objid AND local.refclassid='pg_catalog.pg_namespace'::regclass
 AND (pg_catalog.pg_is_other_temp_schema(n.oid) OR n.oid=pg_catalog.pg_my_temp_schema()))) THEN 'persistent object ownership'
 WHEN EXISTS (SELECT FROM roles r,db WHERE pg_catalog.has_database_privilege(r.oid,db.oid,'CREATE')) THEN 'database creation privileges'
 WHEN EXISTS (SELECT FROM roles r,pg_catalog.pg_namespace n
 WHERE n.nspname NOT LIKE 'pg_temp_%' AND n.nspname NOT LIKE 'pg_toast_temp_%'
 AND pg_catalog.has_schema_privilege(r.oid,n.oid,'CREATE')) THEN 'schema creation privileges'
 WHEN EXISTS (SELECT FROM roles r,pg_catalog.pg_class c,table_privileges p WHERE c.relpersistence<>'t'
 AND c.relkind IN ('r','p','v','m','f') AND
 (pg_catalog.has_table_privilege(r.oid,c.oid,CASE WHEN c.oid='pg_catalog.pg_settings'::regclass THEN p.disallowed_settings ELSE p.disallowed END)
 OR pg_catalog.has_any_column_privilege(r.oid,c.oid,CASE WHEN c.oid='pg_catalog.pg_settings'::regclass THEN 'INSERT,REFERENCES' ELSE 'INSERT,UPDATE,REFERENCES' END))) THEN 'table or column write privileges'
 WHEN EXISTS (SELECT FROM roles r,pg_catalog.pg_class c WHERE c.relpersistence<>'t' AND c.relkind='S'
 AND pg_catalog.has_sequence_privilege(r.oid,c.oid,'USAGE,UPDATE')) THEN 'sequence write privileges'
 WHEN EXISTS (SELECT FROM pg_catalog.pg_largeobject_metadata l,
 LATERAL pg_catalog.aclexplode(COALESCE(l.lomacl,pg_catalog.acldefault('L',l.lomowner))) a
 WHERE a.privilege_type='UPDATE' AND (a.grantee=0 OR EXISTS
 (SELECT FROM roles r WHERE pg_catalog.pg_has_role(r.oid,a.grantee,'USAGE')))) THEN 'large-object write privileges'
 WHEN EXISTS (SELECT FROM pg_catalog.pg_parameter_acl p,LATERAL pg_catalog.aclexplode(p.paracl) a
 WHERE a.privilege_type='ALTER SYSTEM' AND (a.grantee=0 OR EXISTS
 (SELECT FROM roles r WHERE pg_catalog.pg_has_role(r.oid,a.grantee,'USAGE')))) THEN 'persistent server-setting privileges' ELSE '' END

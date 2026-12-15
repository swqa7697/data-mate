SELECT polname::text,
 CASE polcmd WHEN '*' THEN 'all' WHEN 'r' THEN 'select' WHEN 'a' THEN 'insert' WHEN 'w' THEN 'update' ELSE 'delete' END,polpermissive,
 ARRAY(SELECT CASE WHEN role=0 THEN 'public' ELSE pg_catalog.pg_get_userbyid(role)::text END FROM pg_catalog.unnest(polroles) role ORDER BY role),
 pg_catalog.pg_get_expr(polqual,polrelid),pg_catalog.pg_get_expr(polwithcheck,polrelid)
 FROM pg_catalog.pg_policy WHERE polrelid=$1 ORDER BY polname::text COLLATE "C"

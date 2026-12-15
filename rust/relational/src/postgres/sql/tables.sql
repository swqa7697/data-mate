SELECT n.nspname,c.relname,c.relkind::text FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace WHERE c.relkind IN ('r','p','v','m','f')
 AND ($1::text='' OR n.nspname=$1) AND (n.nspname::text COLLATE "C",c.relname::text COLLATE "C") > ($2::text COLLATE "C",$3::text COLLATE "C")
 ORDER BY n.nspname::text COLLATE "C",c.relname::text COLLATE "C" LIMIT $4

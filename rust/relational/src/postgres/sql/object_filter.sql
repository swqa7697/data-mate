AND n.nspname=$1 AND o.name=$2 AND o.kind=$3
 AND CASE WHEN o.kind='routine' THEN pg_catalog.pg_get_function_identity_arguments(o.oid)=$4 ELSE true END

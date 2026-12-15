AND ($1::text='' OR n.nspname=$1) AND ($2::text='' OR o.kind=$2)
 AND (n.nspname::text COLLATE "C",o.name::text COLLATE "C",o.kind COLLATE "C",o.oid) > ($3::text COLLATE "C",$4::text COLLATE "C",$5::text COLLATE "C",$6::oid)
 ORDER BY n.nspname::text COLLATE "C",o.name::text COLLATE "C",o.kind COLLATE "C",o.oid LIMIT $7

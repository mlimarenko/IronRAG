set final_url = $2,
canonical_url = $3,
host_classification = coalesce($4::web_candidate_host_classification, host_classification),
candidate_state = $5::web_candidate_state,
classification_reason = $6,
classification_detail = $7,
content_type = $8,
http_status = $9

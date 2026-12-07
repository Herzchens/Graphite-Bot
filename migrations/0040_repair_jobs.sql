BEGIN;

CREATE TABLE repair_jobs (
    job_id UUID PRIMARY KEY REFERENCES service_jobs(id),
    item_instance_id UUID NOT NULL REFERENCES item_instances(id),
    material_key TEXT NOT NULL,
    material_units BIGINT NOT NULL CHECK (material_units > 0),
    ready_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX repair_jobs_item_idx ON repair_jobs (item_instance_id);

COMMIT;

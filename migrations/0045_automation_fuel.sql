BEGIN;

-- Coal loaded into a machine hopper (spec section 43: fixed at 32).
ALTER TABLE automation_machines
    ADD COLUMN fuel_coal INTEGER NOT NULL DEFAULT 0 CHECK (fuel_coal BETWEEN 0 AND 32);

COMMIT;

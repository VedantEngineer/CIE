-- When a reference went on to its next move. A saved state is kept for some days after that
-- (ADR 0022, section 9), and the next move itself may be cleaned up long before.
-- Milliseconds since 1970; empty for the present state.
ALTER TABLE reference_move ADD COLUMN left_at INTEGER;
UPDATE reference_move SET left_at = (SELECT n.time FROM reference_move n
    WHERE n.reference = reference_move.reference AND n.number = reference_move.number + 1);

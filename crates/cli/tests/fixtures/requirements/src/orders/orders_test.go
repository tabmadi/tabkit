package orders

import "testing"

func TestOrders(t *testing.T) {
	t.Run("ORD-001 stores a placed order", func(t *testing.T) {})
	t.Run("ORD-003 rejects an empty cart", func(t *testing.T) {})
	t.Run("ORD-009 cites a missing requirement", func(t *testing.T) {})
	t.Run("SHA-256 is not a citation", func(t *testing.T) {})
}

// ORD-013.
func TestRefund(t *testing.T) {
	_ = "a string that names ORD-011 in its middle"
}

func TestORD_014Voids(t *testing.T) {}

package handlers

func grantInHandler(c checker) error {
	return c.Grant(ctx, "user:a", "owner", "order:1")
}

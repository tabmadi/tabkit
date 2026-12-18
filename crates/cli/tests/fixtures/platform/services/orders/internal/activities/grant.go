package activities

func grantInActivity(c checker) error {
	return c.Grant(ctx, "user:a", "owner", "order:1")
}

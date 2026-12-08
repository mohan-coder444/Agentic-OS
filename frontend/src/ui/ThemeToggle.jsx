import { HiOutlineMoon, HiOutlineSun } from "react-icons/hi2";
import { IconButton } from "./primitives";
import { useTheme } from "./theme";

export default function ThemeToggle({ size = "md" }) {
  const { theme, toggle } = useTheme();
  const dark = theme === "dark";
  return (
    <IconButton
      label={dark ? "Switch to light theme" : "Switch to dark theme"}
      size={size}
      onClick={toggle}
    >
      {dark ? <HiOutlineMoon className="h-4 w-4" /> : <HiOutlineSun className="h-4 w-4" />}
    </IconButton>
  );
}

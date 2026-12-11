import { useRef, type ReactNode } from "react";

export function SegmentedControl<Value extends string>({
  value,
  onChange,
  options,
  label,
  className,
  testId,
}: {
  value: Value;
  onChange: (value: Value) => void;
  options: readonly { value: Value; label: ReactNode; testId?: string }[];
  label: string;
  className?: string;
  testId?: string;
}) {
  const buttons = useRef<(HTMLButtonElement | null)[]>([]);
  const tabStop = Math.max(0, options.findIndex((option) => option.value === value));

  return (
    <div
      className={className ? `segmented-control ${className}` : "segmented-control"}
      role="radiogroup"
      aria-label={label}
      data-testid={testId}
    >
      {options.map((option, index) => (
        <button
          key={option.value}
          ref={(element) => {
            buttons.current[index] = element;
          }}
          type="button"
          className="segmented-control-option"
          role="radio"
          aria-checked={value === option.value}
          tabIndex={tabStop === index ? 0 : -1}
          data-testid={option.testId}
          onClick={() => onChange(option.value)}
          onKeyDown={(event) => {
            let step: number;
            switch (event.key) {
              case "ArrowRight":
              case "ArrowDown":
                step = 1;
                break;
              case "ArrowLeft":
              case "ArrowUp":
                step = -1;
                break;
              default:
                return;
            }
            event.preventDefault();
            const next = (index + step + options.length) % options.length;
            buttons.current[next]?.focus();
            onChange(options[next].value);
          }}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

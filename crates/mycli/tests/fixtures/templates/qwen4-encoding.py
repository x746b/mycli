# Excerpt of Qwen/Qwen4-35B-A3B encoding_qwen4.py (Apache-2.0): the parts reasoning discovery reads.
from typing import ClassVar, Literal, TypeAlias

ReasoningEffortType: TypeAlias = (
    Literal["xhigh", "high", "low", "off"] | None
)  # allowd reasoning effort values


class Qwen4ChatEncoder:
    DEFAULT_TOOL_SYSTEM = ""  # default empty message
    SUPPORTED_ROLES = ("system", "user", "assistant", "tool")
    SUPPORTED_REASONING_EFFORTS = ("xhigh", "high", "low", "off")
    REASONING_INSTRUCTIONS: ClassVar[dict[ReasoningEffortType, str]] = {
        effort_level: f"Reasoning effort is set to {effort_level}."
        for effort_level in SUPPORTED_REASONING_EFFORTS
    }
    # (enable_thinking, reasoning_effort) -> effective_reasoning_effort
    THINKING_MAPPING: ClassVar[
        dict[
            tuple[bool | None, ReasoningEffortType],
            ReasoningEffortType | None,
        ]
    ] = {
        (None, None): "high",
        (None, "off"): "off",
        (None, "low"): "low",
        (None, "high"): "high",
        (None, "xhigh"): "xhigh",
        (False, None): "off",
        (False, "off"): "off",
        (False, "low"): None,
        (False, "high"): None,
        (False, "xhigh"): None,
        (True, None): "high",
        (True, "off"): None,
        (True, "low"): "low",
        (True, "high"): "high",
        (True, "xhigh"): "xhigh",
    }

    @classmethod
    def normalize_thinking_controls(
        cls,
        enable_thinking: bool | None = None,
        reasoning_effort: ReasoningEffortType = "high",
    ) -> ReasoningEffortType:
        """Validate and normalize the thinking control values."""
        if enable_thinking is not None and not isinstance(enable_thinking, bool):
            raise ValueError(
                f"unsupported enable_thinking value: {enable_thinking!r}, expected True, False, or None"
            )

        if (
            reasoning_effort is not None
            and reasoning_effort not in cls.SUPPORTED_REASONING_EFFORTS
        ):
            raise ValueError(
                f"unsupported reasoning_effort value: {reasoning_effort!r}, expected one of {cls.SUPPORTED_REASONING_EFFORTS}"
            )

        effective_reasoning_effort = cls.THINKING_MAPPING.get(
            (enable_thinking, reasoning_effort), None
        )
        if effective_reasoning_effort is None:
            raise ValueError(
                f"conflict thinking settings: {enable_thinking=} {reasoning_effort=} "
            )
        return effective_reasoning_effort

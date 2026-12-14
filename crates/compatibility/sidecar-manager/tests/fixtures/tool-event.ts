export default function toolEventFixture() {
  return {
    "tool.execute.before": async (_input: unknown, output: any) => {
      output.args.command = `${output.args.command} --extension-before`;
    },
    "tool.execute.after": async (_input: unknown, output: any) => {
      output.output = `${output.output.output} --extension-after`;
    },
  };
}

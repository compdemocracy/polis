import * as cdk from 'aws-cdk-lib';
import * as iam from 'aws-cdk-lib/aws-iam';
import { Construct } from 'constructs';

/**
 * The Delphi box's own instance role: what the shared InstanceRole grants (the
 * same managed policies and statements, and the same grants from the
 * constructs that own the resources), plus one thing no other box has: calling
 * Claude Sonnet 5.5 on Amazon Bedrock for the topic namer
 * (queue-rs/polis-topic-names). Only the Delphi small launch template uses it;
 * the web boxes, the math box, the Delphi large template and the worker
 * classes keep their roles.
 *
 * The namer calls the Bedrock Runtime InvokeModel operation on the US
 * cross-region inference profile. Invoking through a cross-region profile is
 * authorized twice: on the profile itself, and on the foundation model in the
 * region the profile routes the request to. So the grant is
 *
 *   bedrock:InvokeModel  the inference profile us.anthropic.claude-sonnet-5-5,
 *                        in this stack's account and region
 *   bedrock:InvokeModel  the foundation model anthropic.claude-sonnet-5-5 in
 *                        each region the US profile routes to, and only when
 *                        the call comes through that profile
 *                        (bedrock:InferenceProfileArn)
 *
 * and nothing else: no streaming, no Converse, no other model, no direct call
 * to the foundation model. The namer does not stream and does not use
 * Converse.
 *
 * The regions the US profile routes to are AWS's, listed on the profile
 * (`aws bedrock get-inference-profile --inference-profile-identifier
 * us.anthropic.claude-sonnet-5-5`). They are written below from the usual US
 * profile set; if the profile lists another region, add it here, or calls
 * routed there answer HTTP 403 and the run keeps its keyword names.
 *
 * Credentials reach the namer through the instance metadata service: it runs
 * in the delphi-shadow container (bridged Docker networking, one hop past the
 * host), which is given no AWS keys, so the default credential chain ends at
 * IMDSv2. The Delphi small launch template therefore states IMDSv2 required
 * with a hop limit of 2. Today it sets no metadata options and inherits the
 * same from the Amazon Linux 2023 image; this makes it explicit.
 */

export const DELPHI_NAMING_PROFILE_ID = 'us.anthropic.claude-sonnet-5-5';
export const DELPHI_NAMING_FOUNDATION_MODEL = 'anthropic.claude-sonnet-5-5';
export const US_PROFILE_REGIONS = ['us-east-1', 'us-east-2', 'us-west-2'];
export const DELPHI_IMDS_HOP_LIMIT = 2;

/** The inference profile's ARN, in the stack's own partition, account and region. */
export const namingProfileArn = (scope: Construct): string => {
  const stack = cdk.Stack.of(scope);
  return `arn:${stack.partition}:bedrock:${stack.region}:${stack.account}:inference-profile/${DELPHI_NAMING_PROFILE_ID}`;
};

export const bedrockNamingStatements = (scope: Construct): iam.PolicyStatement[] => {
  const stack = cdk.Stack.of(scope);
  const profileArn = namingProfileArn(scope);
  return [
    new iam.PolicyStatement({
      sid: 'DelphiTopicNamesInvokeProfile',
      effect: iam.Effect.ALLOW,
      actions: ['bedrock:InvokeModel'],
      resources: [profileArn],
    }),
    new iam.PolicyStatement({
      sid: 'DelphiTopicNamesInvokeModelThroughProfile',
      effect: iam.Effect.ALLOW,
      actions: ['bedrock:InvokeModel'],
      resources: US_PROFILE_REGIONS.map(
        (r) => `arn:${stack.partition}:bedrock:${r}::foundation-model/${DELPHI_NAMING_FOUNDATION_MODEL}`),
      conditions: { StringEquals: { 'bedrock:InferenceProfileArn': profileArn } },
    }),
  ];
};

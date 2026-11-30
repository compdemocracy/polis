import * as cdk from 'aws-cdk-lib';
import { Template } from 'aws-cdk-lib/assertions';
import { CdkStack } from '../lib/cdk-stack';
import { DELPHI_IMDS_HOP_LIMIT, DELPHI_NAMING_PROFILE_ID, US_PROFILE_REGIONS } from '../delphiRole';

// The production stack, synthesized the way it is deployed, without asset bundling.
const synth = () => {
  const app = new cdk.App({
    context: { 'aws:cdk:bundling-stacks': [], enableCiEc2: true, enableBuildBox: true },
  });
  const stack = new CdkStack(app, 'CdkStack', {
    env: { account: '123456789012', region: 'us-east-1' },
    envFile: '/dev/null',
    enableSSHAccess: false,
    enableOllama: false,
  });
  return Template.fromStack(stack).toJSON() as Record<string, any>;
};

const t = synth();
const resources = Object.entries(t.Resources) as [string, any][];
const ofType = (type: string) => resources.filter(([, r]) => r.Type === type);
const roleId = (prefix: string) => {
  const found = ofType('AWS::IAM::Role').filter(([id]) => id.startsWith(prefix) && /^[A-Za-z]+[0-9A-F]{8}$/.test(id));
  const exact = found.filter(([id]) => id.replace(/[0-9A-F]{8}$/, '') === prefix);
  expect(exact).toHaveLength(1);
  return exact[0][0];
};
const templateRole = (templatePrefix: string): string => {
  const [, lt] = ofType('AWS::EC2::LaunchTemplate').find(([id]) => id.startsWith(templatePrefix))!;
  const profileId = lt.Properties.LaunchTemplateData.IamInstanceProfile.Arn['Fn::GetAtt'][0];
  return t.Resources[profileId].Properties.Roles[0].Ref;
};
// The template's partition reference read as the commercial partition, so an
// ARN can be compared as a string.
const flat = (v: any): any => {
  if (Array.isArray(v)) return v.map(flat);
  if (v && typeof v === 'object') {
    if (v['Fn::Join']) return v['Fn::Join'][1].map(flat).join(v['Fn::Join'][0]);
    if (v.Ref === 'AWS::Partition') return 'aws';
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, flat(x)]));
  }
  return v;
};
const policiesOf = (role: string) => ofType('AWS::IAM::Policy')
  .filter(([, p]) => (p.Properties.Roles ?? []).some((r: any) => r.Ref === role))
  .flatMap(([, p]) => p.Properties.PolicyDocument.Statement);

test('only the Delphi small launch template uses the Delphi role', () => {
  const instanceRole = roleId('InstanceRole');
  const delphiRole = roleId('DelphiInstanceRole');
  expect(templateRole('DelphiSmallLaunchTemplate')).toBe(delphiRole);
  for (const other of ['WebLaunchTemplate', 'MathWorkerLaunchTemplate', 'DelphiLargeLaunchTemplate']) {
    expect(templateRole(other)).toBe(instanceRole);
  }
});

test('the Delphi role has the shared role\'s managed policies', () => {
  const managed = (id: string) => JSON.stringify(t.Resources[id].Properties.ManagedPolicyArns);
  expect(managed(roleId('DelphiInstanceRole'))).toBe(managed(roleId('InstanceRole')));
});

test('bedrock:InvokeModel on the profile and the models it routes to, on the Delphi role only', () => {
  const bedrock = (s: any) => JSON.stringify(s.Action).includes('bedrock:');
  expect(policiesOf(roleId('InstanceRole')).filter(bedrock)).toEqual([]);
  const everyBedrock = ofType('AWS::IAM::Policy')
    .flatMap(([, p]) => p.Properties.PolicyDocument.Statement).filter(bedrock);
  const statements = flat(policiesOf(roleId('DelphiInstanceRole')).filter(bedrock));
  expect(everyBedrock).toHaveLength(2);
  expect(statements).toHaveLength(2);
  const profileArn = `arn:aws:bedrock:us-east-1:123456789012:inference-profile/${DELPHI_NAMING_PROFILE_ID}`;
  const profile = statements.find((s: any) => s.Sid === 'DelphiTopicNamesInvokeProfile');
  expect(profile).toEqual({
    Sid: 'DelphiTopicNamesInvokeProfile', Effect: 'Allow', Action: 'bedrock:InvokeModel', Resource: profileArn,
  });
  const models = statements.find((s: any) => s.Sid === 'DelphiTopicNamesInvokeModelThroughProfile');
  expect(models).toEqual({
    Sid: 'DelphiTopicNamesInvokeModelThroughProfile',
    Effect: 'Allow',
    Action: 'bedrock:InvokeModel',
    Resource: US_PROFILE_REGIONS.map((r) => `arn:aws:bedrock:${r}::foundation-model/anthropic.claude-sonnet-5-5`),
    Condition: { StringEquals: { 'bedrock:InferenceProfileArn': profileArn } },
  });
});

test('the Delphi small template states IMDSv2 required with hop limit 2', () => {
  const [, lt] = ofType('AWS::EC2::LaunchTemplate').find(([id]) => id.startsWith('DelphiSmallLaunchTemplate'))!;
  expect(lt.Properties.LaunchTemplateData.MetadataOptions).toEqual({
    HttpEndpoint: 'enabled', HttpTokens: 'required', HttpPutResponseHopLimit: DELPHI_IMDS_HOP_LIMIT,
  });
});

test('the Delphi role reads what the shared role reads from the stack\'s own resources', () => {
  // Every resource-scoped grant on the shared role (secrets, the deployment
  // bucket, the image repositories, the agent config asset) is on the Delphi
  // role too.
  const resourcesOf = (role: string) => new Set(policiesOf(role)
    .filter((s: any) => !JSON.stringify(s.Action).includes('bedrock:'))
    .map((s: any) => JSON.stringify([s.Action, s.Resource])));
  const shared = resourcesOf(roleId('InstanceRole'));
  const delphi = resourcesOf(roleId('DelphiInstanceRole'));
  for (const s of shared) {
    if (s.includes('OpsDashboards')) continue;
    expect(delphi.has(s)).toBe(true);
  }
});
